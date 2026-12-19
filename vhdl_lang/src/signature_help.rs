// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

//! The formals of the subprogram call or map aspect around a cursor.
//!
//! A statement that is being typed often does not parse and is then missing
//! from the syntax tree. The call is therefore located from the tokens before
//! the cursor, and its name is looked up by scope when the tree has no reference.

use crate::analysis::DesignRoot;
use crate::ast::search::{
    DeclarationItem, Finished, Found, FoundDeclaration, NotFinished, SearchState, Searcher,
};
use crate::ast::{
    ConcurrentStatement, Designator, InterfaceObjectDeclaration, InterfaceType, MapAspect,
    ModeIndication, ObjectClass, SubprogramSpecification,
};
use crate::completion::tokenizer::tokenize_input;
use crate::data::Symbol;
use crate::named_entity::{NamedEntities, OverloadedEnt, Region, Visibility, Visible};
use crate::syntax::{Kind, Value};
use crate::{
    AnyEntKind, Design, EntRef, EntityId, HasEntityId, HasTokenSpan, InterfaceEnt, Overloaded,
    Position, Related, Source, SrcPos, Token, TokenAccess,
};
use fnv::{FnvHashMap, FnvHashSet};
use itertools::Itertools;
use std::ops::Range;

/// Lists of at most this many formals are shown in full
const MAX_FORMALS: usize = 10;
/// The number of formals shown of a longer list
const WINDOW: usize = 7;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct SignatureHelp {
    pub signatures: Vec<SignatureInformation>,
    pub active_signature: usize,
}

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct SignatureInformation {
    pub label: String,
    /// Where the shown formals are in `label`, in UTF-16 code units
    pub parameters: Vec<Range<usize>>,
    /// Index into `parameters`
    pub active_parameter: Option<usize>,
}

/// The signatures of the innermost call or map aspect that the cursor is in.
///
/// `library` is the library of the file. It stands in for `work` when no
/// design unit of the file was analysed.
pub fn signature_help(
    root: &DesignRoot,
    source: &Source,
    cursor: Position,
    library: Option<&Symbol>,
) -> Option<SignatureHelp> {
    let tokens = tokenize_input(root.symbols(), source, cursor);
    let mut scope = None;
    let mut end = tokens.len();
    while let Some(open) = open_parenthesis(&tokens[..end]) {
        let scope = scope.get_or_insert_with(|| Scope::at(root, source, cursor, &tokens, library));
        if let Some((callees, resolved)) = callees_at(root, source, cursor, scope, &tokens, open) {
            let arguments = Arguments::new(&tokens[open + 1..]);
            return Some(to_signature_help(root, &callees, resolved, &arguments));
        }
        // Not a call, try the enclosing parenthesis
        end = open;
    }
    None
}

/// Whether the parenthesis that is still open at the end of `tokens` is the
/// one of a port map or generic map.
pub(crate) fn in_map_aspect(tokens: &[Token]) -> bool {
    open_parenthesis(tokens)
        .and_then(|open| open.checked_sub(1))
        .is_some_and(|before| tokens[before].kind == Kind::Map)
}

/// The formals of the map aspect that `tokens` end in, without the ones that
/// already are associated by name. For a map aspect that is not in the syntax
/// tree because its statement does not parse.
pub(crate) fn map_formals<'a>(
    root: &'a DesignRoot,
    source: &Source,
    cursor: Position,
    tokens: &[Token],
    library: Option<&Symbol>,
) -> Option<Vec<EntRef<'a>>> {
    if !in_map_aspect(tokens) {
        return None;
    }
    let open = open_parenthesis(tokens)?;
    let scope = Scope::at(root, source, cursor, tokens, library);
    let (callees, _) = callees_at(root, source, cursor, &scope, tokens, open)?;
    let mut formals = callees.into_iter().next()?.formals;
    let named = named_formals(&tokens[open + 1..]);
    formals.retain(|formal| {
        !matches!(formal.designator(), Designator::Identifier(name) if named.contains(name))
    });
    Some(formals)
}

/// The first name of each formal part in the associations of `tokens`,
/// so that `data(3 downto 0) =>` gives `data`.
fn named_formals(tokens: &[Token]) -> FnvHashSet<Symbol> {
    let mut named = FnvHashSet::default();
    // The first name of the association, until it turns out to be a formal part
    let mut first = None;
    let mut depth = 0usize;
    for token in tokens {
        match token.kind {
            Kind::LeftPar => depth += 1,
            Kind::RightPar => depth = depth.saturating_sub(1),
            Kind::Comma if depth == 0 => first = None,
            Kind::RightArrow if depth == 0 => named.extend(first.take()),
            Kind::Identifier if first.is_none() => first = identifier(token).cloned(),
            _ => {}
        }
    }
    named
}

/// The index of the parenthesis that is still open at the end of `tokens`.
fn open_parenthesis(tokens: &[Token]) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, token) in tokens.iter().enumerate().rev() {
        match token.kind {
            Kind::RightPar => depth += 1,
            Kind::LeftPar if depth == 0 => return Some(idx),
            Kind::LeftPar => depth -= 1,
            Kind::SemiColon if depth == 0 => return None,
            _ => {}
        }
    }
    None
}

/// What was typed after the open parenthesis.
struct Arguments<'t> {
    /// Number of associations before the current one
    index: usize,
    /// The current association
    current: &'t [Token],
    /// The formal part of the current association, if it has one
    formal_part: Option<&'t [Token]>,
    /// An earlier association has a formal part
    after_named: bool,
}

impl<'t> Arguments<'t> {
    fn new(tokens: &'t [Token]) -> Self {
        let mut index = 0;
        let mut start = 0;
        let mut arrow = None;
        let mut after_named = false;
        let mut depth = 0usize;
        for (idx, token) in tokens.iter().enumerate() {
            match token.kind {
                Kind::LeftPar => depth += 1,
                Kind::RightPar => depth = depth.saturating_sub(1),
                Kind::Comma if depth == 0 => {
                    after_named |= arrow.is_some();
                    arrow = None;
                    index += 1;
                    start = idx + 1;
                }
                Kind::RightArrow if depth == 0 && arrow.is_none() => arrow = Some(idx),
                _ => {}
            }
        }
        Arguments {
            index,
            current: &tokens[start..],
            formal_part: arrow.map(|arrow| &tokens[start..arrow]),
            after_named,
        }
    }

    /// The formal that the current association belongs to.
    fn active_formal(&self, formals: &[EntRef<'_>]) -> Option<usize> {
        let by_name = |token: &Token| {
            let symbol = identifier(token)?;
            formals
                .iter()
                .position(|formal| matches!(formal.designator(), Designator::Identifier(name) if name == symbol))
        };
        if let Some(formal_part) = self.formal_part {
            // The first match, so that `data(3 downto 0) =>` selects `data`
            formal_part.iter().find_map(by_name)
        } else if self.after_named {
            match self.current {
                [token] => by_name(token),
                _ => None,
            }
        } else {
            Some(self.index).filter(|index| *index < formals.len())
        }
    }
}

fn identifier(token: &Token) -> Option<&Symbol> {
    match (&token.kind, &token.value) {
        (Kind::Identifier, Value::Identifier(symbol)) => Some(symbol),
        _ => None,
    }
}

/// The selected name that `tokens` ends with, and the index where it starts.
pub(crate) fn name_before(tokens: &[Token]) -> Option<(usize, Vec<Symbol>)> {
    let mut start = tokens.len().checked_sub(1)?;
    let mut name = vec![identifier(&tokens[start])?.clone()];
    while start >= 2 && tokens[start - 1].kind == Kind::Dot {
        let Some(symbol) = identifier(&tokens[start - 2]) else {
            break;
        };
        name.push(symbol.clone());
        start -= 2;
    }
    name.reverse();
    Some((start, name))
}

/// Something with formals
struct Callee<'a> {
    /// The text before the list of formals
    prefix: String,
    formals: Vec<EntRef<'a>>,
    /// The text after the list of formals
    suffix: &'static str,
    /// The function whose return type ends the label
    function: Option<OverloadedEnt<'a>>,
}

impl<'a> Callee<'a> {
    fn subprogram(ent: OverloadedEnt<'a>) -> Self {
        let kind = if ent.is_function() {
            "function"
        } else {
            "procedure"
        };
        let formals: Vec<_> = ent
            .formals()
            .iter()
            .map(|formal| formal.into_inner())
            .collect();
        let (open, close) = if formals.is_empty() {
            ("", "")
        } else {
            ("(", ")")
        };
        Callee {
            prefix: format!("{kind} {}{open}", ent.designator()),
            formals,
            suffix: close,
            function: ent.is_function().then_some(ent),
        }
    }

    /// The ports or generics of an entity, component or uninstantiated package.
    fn interface(ent: EntRef<'a>, list: InterfaceList) -> Option<Self> {
        let (kind, region) = match ent.kind() {
            AnyEntKind::Component(region) => ("component", region),
            AnyEntKind::Design(Design::Entity(_, region)) => ("entity", region),
            AnyEntKind::Design(Design::UninstPackage(_, region)) => ("package", region),
            _ => return None,
        };
        let (ports, generics) = region.ports_and_generics();
        let (keyword, formals) = match list {
            InterfaceList::Port => ("port", ports),
            InterfaceList::Generic => ("generic", generics),
        };
        Some(Callee {
            prefix: format!("{kind} {} {keyword} (", ent.designator()),
            formals: formals.iter().map(InterfaceEnt::inner).collect(),
            suffix: ")",
            function: None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InterfaceList {
    Port,
    Generic,
}

/// The callees that the parenthesis at `tokens[open]` belongs to,
/// and the index of the one that the analysis selected.
fn callees_at<'a>(
    root: &'a DesignRoot,
    source: &Source,
    cursor: Position,
    scope: &Scope<'a>,
    tokens: &[Token],
    open: usize,
) -> Option<(Vec<Callee<'a>>, Option<usize>)> {
    let before = &tokens[..open];
    if let [.., list, Token {
        kind: Kind::Map, ..
    }] = before
    {
        let list = match list.kind {
            Kind::Port => InterfaceList::Port,
            Kind::Generic => InterfaceList::Generic,
            _ => return None,
        };
        let unit = instantiated_unit_in_tree(root, source, cursor, list)
            .or_else(|| instantiated_unit_from_tokens(scope, &before[..before.len() - 2]))?;
        return Some((vec![Callee::interface(unit, list)?], None));
    }

    let (start, name) = name_before(before)?;
    if let Some(Kind::Tick | Kind::Function | Kind::Procedure) =
        start.checked_sub(1).map(|idx| before[idx].kind)
    {
        // An attribute or a declaration
        return None;
    }

    let mut subprograms = Vec::new();
    for ent in scope.resolve(&name) {
        let Some(subprogram) = as_subprogram(ent) else {
            // Hidden by something that cannot be called
            break;
        };
        let key = subprogram.subprogram_key();
        if !subprograms
            .iter()
            .any(|other: &OverloadedEnt<'a>| other.subprogram_key() == key)
        {
            subprograms.push(subprogram);
        }
    }

    let mut resolved = None;
    if let Some((_, ent)) = root.item_at_cursor(source, tokens[open - 1].pos.start()) {
        let subprogram = as_subprogram(ent)?;
        let key = subprogram.subprogram_key();
        let index = subprograms
            .iter()
            .position(|other| other.subprogram_key() == key);
        resolved = Some(index.unwrap_or_else(|| {
            subprograms.insert(0, subprogram);
            0
        }));
    }
    if subprograms.is_empty() {
        return None;
    }
    let callees = subprograms.into_iter().map(Callee::subprogram).collect();
    Some((callees, resolved))
}

fn as_subprogram(ent: EntRef<'_>) -> Option<OverloadedEnt<'_>> {
    let subprogram = OverloadedEnt::from_any(ent)?;
    if matches!(subprogram.kind(), Overloaded::EnumLiteral(_)) {
        None
    } else {
        Some(subprogram)
    }
}

/// The unit of the instantiation whose map aspect contains the cursor, from the syntax tree.
fn instantiated_unit_in_tree<'a>(
    root: &'a DesignRoot,
    source: &Source,
    cursor: Position,
    list: InterfaceList,
) -> Option<EntRef<'a>> {
    let mut searcher = InstantiationSearcher {
        cursor,
        list,
        unit: None,
    };
    let _ = root.search_source(source, &mut searcher);
    searcher.unit.map(|id| root.get_ent(id))
}

struct InstantiationSearcher {
    cursor: Position,
    list: InterfaceList,
    unit: Option<EntityId>,
}

impl InstantiationSearcher {
    /// Returns true when the cursor is in `map`
    fn check(
        &mut self,
        ctx: &dyn TokenAccess,
        list: InterfaceList,
        map: &Option<MapAspect>,
        unit: Option<EntityId>,
    ) -> bool {
        let Some(map) = map else {
            return false;
        };
        if list != self.list || !map.get_span(ctx).contains(self.cursor) {
            return false;
        }
        self.unit = unit;
        true
    }
}

impl Searcher for InstantiationSearcher {
    fn search_decl(&mut self, ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        let found = match &decl.ast {
            DeclarationItem::ConcurrentStatement(stmt) => match &stmt.statement.item {
                ConcurrentStatement::Instance(inst) => {
                    let unit = inst.entity_reference();
                    self.check(ctx, InterfaceList::Generic, &inst.generic_map, unit)
                        || self.check(ctx, InterfaceList::Port, &inst.port_map, unit)
                }
                _ => false,
            },
            DeclarationItem::PackageInstance(inst) => {
                let unit = inst.package_name.item.get_suffix_reference();
                self.check(ctx, InterfaceList::Generic, &inst.generic_map, unit)
            }
            _ => false,
        };
        if found {
            Finished(Found)
        } else {
            NotFinished
        }
    }
}

/// The instantiated unit named by the tokens before `port map` or `generic map`.
fn instantiated_unit_from_tokens<'a>(scope: &Scope<'a>, tokens: &[Token]) -> Option<EntRef<'a>> {
    let mut end = tokens.len();
    // Skip a generic map and an architecture name
    while end > 0 && tokens[end - 1].kind == Kind::RightPar {
        end = matching_parenthesis(&tokens[..end])?;
        if let [.., Token {
            kind: Kind::Generic,
            ..
        }, Token {
            kind: Kind::Map, ..
        }] = &tokens[..end]
        {
            end -= 2;
        }
    }
    let (start, name) = name_before(&tokens[..end])?;
    let keyword = tokens[..start].last()?.kind;
    let found = scope.resolve(&name).into_iter().next();
    match keyword {
        Kind::Entity | Kind::New => found,
        // A component that is not found is taken to be bound by default,
        // to the entity of the same name
        Kind::Component | Kind::Colon => found.or_else(|| match &name[..] {
            [name] => scope.entity_of_work(name),
            _ => None,
        }),
        _ => None,
    }
}

/// The index of the parenthesis that the last token of `tokens` closes.
fn matching_parenthesis(tokens: &[Token]) -> Option<usize> {
    let mut depth = 0usize;
    for (idx, token) in tokens.iter().enumerate().rev() {
        match token.kind {
            Kind::RightPar => depth += 1,
            Kind::LeftPar => {
                depth -= 1;
                if depth == 0 {
                    return Some(idx);
                }
            }
            _ => {}
        }
    }
    None
}

/// The declarations that can be seen from a cursor, as far as they are
/// known after analysis: the design unit, what its use clauses make visible
/// and the declarations of the enclosing subprogram bodies.
pub(crate) struct Scope<'a> {
    root: &'a DesignRoot,
    /// The design unit around the cursor. When that unit was not analysed,
    /// the unit before it in the file, which often is its entity or package.
    design: Option<EntRef<'a>>,
    /// The entity or package of the last architecture or package body that
    /// starts before the cursor, when no design unit around the cursor was analysed
    primary: Option<EntRef<'a>>,
    locals: Vec<EntRef<'a>>,
    /// The library of the file
    library: Option<Symbol>,
    /// The use clauses before the cursor, read from the tokens.
    /// Only filled in when no design unit around the cursor was analysed.
    used: Vec<UsedName>,
}

/// A name of a use clause
struct UsedName {
    /// The library and the package
    prefix: Vec<Symbol>,
    /// The declaration that is made visible, or none for `all`
    suffix: Option<Symbol>,
}

/// The names of the use clauses in `tokens`.
fn use_clauses(tokens: &[Token]) -> Vec<UsedName> {
    let mut used = Vec::new();
    let mut tokens = tokens.iter().peekable();
    while let Some(token) = tokens.next() {
        if token.kind != Kind::Use {
            continue;
        }
        loop {
            let mut prefix = Vec::new();
            let mut all = false;
            while let Some(symbol) = tokens.peek().and_then(|token| identifier(token)) {
                prefix.push(symbol.clone());
                tokens.next();
                if tokens.next_if(|token| token.kind == Kind::Dot).is_none() {
                    break;
                }
                all = tokens.next_if(|token| token.kind == Kind::All).is_some();
            }
            let suffix = if all { None } else { prefix.pop() };
            if !prefix.is_empty() {
                used.push(UsedName { prefix, suffix });
            }
            if tokens.next_if(|token| token.kind == Kind::Comma).is_none() {
                break;
            }
        }
    }
    used
}

/// The name of the primary unit of the last architecture or package body
/// that starts in `tokens`.
fn primary_unit_name(tokens: &[Token]) -> Option<&Symbol> {
    for (idx, token) in tokens.iter().enumerate().rev() {
        if idx > 0 && tokens[idx - 1].kind == Kind::End {
            continue;
        }
        let name = match (token.kind, &tokens[idx + 1..]) {
            (Kind::Architecture, [_, of, name, ..]) if of.kind == Kind::Of => name,
            (Kind::Package, [body, name, ..]) if body.kind == Kind::Body => name,
            // An entity starts here
            (Kind::Entity, [_, is, ..]) if is.kind == Kind::Is => return None,
            _ => continue,
        };
        return identifier(name);
    }
    None
}

impl<'a> Scope<'a> {
    pub(crate) fn at(
        root: &'a DesignRoot,
        source: &Source,
        cursor: Position,
        tokens: &[Token],
        library: Option<&Symbol>,
    ) -> Self {
        let mut searcher = ScopeSearcher {
            cursor,
            design: None,
            preceding: None,
            locals: Vec::new(),
        };
        let _ = root.search_source(source, &mut searcher);
        let design = searcher
            .design
            .or(searcher.preceding.map(|(_, id)| id))
            .map(|id| root.get_ent(id));
        let mut used = Vec::new();
        if searcher.design.is_none() {
            // What every design unit sees, and what the file says it uses
            used.push(UsedName {
                prefix: vec![root.symbol_utf8("std"), root.symbol_utf8("standard")],
                suffix: None,
            });
            used.extend(use_clauses(tokens));
        }
        let mut scope = Scope {
            root,
            library: design
                .and_then(|ent| ent.library_name())
                .or(library)
                .cloned(),
            used,
            design,
            primary: None,
            // Innermost first
            locals: searcher
                .locals
                .into_iter()
                .rev()
                .map(|id| root.get_ent(id))
                .collect(),
        };
        if searcher.design.is_none() {
            scope.primary = primary_unit_name(tokens)
                .and_then(|name| scope.entity_of_work(name))
                .filter(|primary| design.is_none_or(|design| design.id() != primary.id()));
        }
        scope
    }

    /// The design units whose declarations are visible, the nearest first.
    pub(crate) fn designs(&self) -> impl Iterator<Item = EntRef<'a>> + '_ {
        self.design.into_iter().chain(self.primary)
    }

    /// The packages of the use clauses, each with the declaration
    /// that is made visible, or none for all of them.
    pub(crate) fn used(&self) -> impl Iterator<Item = (EntRef<'a>, Option<&Symbol>)> + '_ {
        self.used.iter().filter_map(|used| {
            let package = self.used_package(&used.prefix)?;
            Some((package, used.suffix.as_ref()))
        })
    }

    /// The visible entities with this designator, innermost first.
    fn lookup(&self, designator: &Designator) -> Vec<EntRef<'a>> {
        let mut found: Vec<_> = self
            .locals
            .iter()
            .filter(|ent| ent.designator() == designator)
            .copied()
            .collect();
        for (visibility, region) in self.designs().filter_map(design_scope) {
            if let Some(named) = region.lookup_immediate(designator) {
                push_named(&mut found, named);
            }
            let mut visible = Visible::default();
            region.visibility.lookup_into(designator, &mut visible);
            if let Some(visibility) = visibility {
                visibility.lookup_into(designator, &mut visible);
            }
            if let Ok(Some(named)) = visible.into_unambiguous(designator) {
                push_named(&mut found, &named);
            }
        }
        for used in self.used.iter() {
            let wanted = match &used.suffix {
                Some(name) => {
                    matches!(designator, Designator::Identifier(symbol) if symbol == name)
                }
                None => true,
            };
            if !wanted {
                continue;
            }
            if let Some(named) = self
                .used_package(&used.prefix)
                .and_then(package_region)
                .and_then(|region| region.lookup_immediate(designator))
            {
                for ent in named_entities(named) {
                    if !found.iter().any(|other| other.id() == ent.id()) {
                        found.push(ent);
                    }
                }
            }
        }
        found
    }

    /// The package that the prefix of a use clause names.
    fn used_package(&self, prefix: &[Symbol]) -> Option<EntRef<'a>> {
        let [library, unit, nested @ ..] = prefix else {
            return None;
        };
        let mut package = match self.library_prefix(library)? {
            Prefix::Library(library) => self.primary_unit(&library, unit),
            _ => self.primary_unit_of_any_library(unit),
        }?;
        for symbol in nested {
            let designator = Designator::Identifier(symbol.clone());
            package = package_region(package)?
                .lookup_immediate(&designator)?
                .first();
        }
        Some(package)
    }

    /// What the name of a library denotes: `work` is the library of the file.
    fn library_prefix(&self, name: &Symbol) -> Option<Prefix<'a>> {
        if *name == self.root.symbol_utf8("work") {
            Some(match &self.library {
                Some(library) => Prefix::Library(library.clone()),
                None => Prefix::AnyLibrary,
            })
        } else if self.root.get_lib(name).is_some() {
            Some(Prefix::Library(name.clone()))
        } else {
            None
        }
    }

    /// The entities that a selected name denotes, following libraries and packages.
    fn resolve(&self, name: &[Symbol]) -> Vec<EntRef<'a>> {
        match self.selected(name) {
            Prefix::Entities(found) => found,
            // The name of a library alone denotes nothing with formals
            Prefix::Library(_) | Prefix::AnyLibrary => Vec::new(),
        }
    }

    /// What a selected name denotes, following libraries and packages.
    pub(crate) fn selected(&self, name: &[Symbol]) -> Prefix<'a> {
        let Some((first, rest)) = name.split_first() else {
            return Prefix::Entities(Vec::new());
        };
        let mut prefix = self.first_prefix(first);
        for symbol in rest {
            let selected = match prefix {
                Prefix::Library(library) => self.primary_unit(&library, symbol),
                Prefix::AnyLibrary => self.primary_unit_of_any_library(symbol),
                Prefix::Entities(found) => match found.first() {
                    Some(ent) if matches!(ent.kind(), AnyEntKind::Library) => ent
                        .library_name()
                        .and_then(|library| self.primary_unit(library, symbol)),
                    Some(ent) => {
                        let mut selected = Vec::new();
                        let designator = Designator::Identifier(symbol.clone());
                        if let Some(named) = package_region(ent)
                            .and_then(|region| region.lookup_immediate(&designator))
                        {
                            push_named(&mut selected, named);
                        }
                        prefix = Prefix::Entities(selected);
                        continue;
                    }
                    None => None,
                },
            };
            prefix = Prefix::Entities(selected.into_iter().collect());
        }
        prefix
    }

    fn first_prefix(&self, first: &Symbol) -> Prefix<'a> {
        let found = self.lookup(&Designator::Identifier(first.clone()));
        if !found.is_empty() {
            Prefix::Entities(found)
        } else {
            self.library_prefix(first)
                .unwrap_or(Prefix::Entities(Vec::new()))
        }
    }

    fn entity_of_work(&self, name: &Symbol) -> Option<EntRef<'a>> {
        self.resolve(&[self.root.symbol_utf8("work"), name.clone()])
            .into_iter()
            .next()
    }

    fn primary_unit(&self, library: &Symbol, name: &Symbol) -> Option<EntRef<'a>> {
        let unit = self.root.get_lib(library)?.primary_unit(name)?;
        let id = unit.unit.get()?.ent_id()?;
        Some(self.root.get_ent(id))
    }

    /// The primary unit with this name, if a single library has one
    fn primary_unit_of_any_library(&self, name: &Symbol) -> Option<EntRef<'a>> {
        self.root
            .libraries()
            .filter_map(|library| self.primary_unit(library.name(), name))
            .exactly_one()
            .ok()
    }
}

/// What a selected name, or the first part of one, denotes
pub(crate) enum Prefix<'a> {
    Entities(Vec<EntRef<'a>>),
    Library(Symbol),
    /// `work`, when the library of the file is not known
    AnyLibrary,
}

fn push_named<'a>(found: &mut Vec<EntRef<'a>>, named: &NamedEntities<'a>) {
    found.extend(named_entities(named));
}

/// The entities of a name, overloads in the order of their declaration
fn named_entities<'a>(named: &NamedEntities<'a>) -> Vec<EntRef<'a>> {
    match named {
        NamedEntities::Single(ent) => vec![ent],
        NamedEntities::Overloaded(overloaded) => overloaded
            .sorted_entities()
            .into_iter()
            .map(|ent| ent.inner())
            .collect(),
    }
}

/// The use clauses and the declarations of a design unit
pub(crate) fn design_scope<'a>(
    ent: EntRef<'a>,
) -> Option<(Option<&'a Visibility<'a>>, &'a Region<'a>)> {
    let AnyEntKind::Design(design) = ent.kind() else {
        return None;
    };
    match design {
        Design::Entity(visibility, region)
        | Design::Architecture(visibility, region, _)
        | Design::Package(visibility, region)
        | Design::PackageBody(visibility, region)
        | Design::UninstPackage(visibility, region) => Some((Some(visibility), region)),
        Design::PackageInstance(region)
        | Design::InterfacePackageInstance(_, region)
        | Design::Context(region) => Some((None, region)),
        Design::Configuration => None,
    }
}

/// The declarations that can be selected from a package
pub(crate) fn package_region<'a>(ent: EntRef<'a>) -> Option<&'a Region<'a>> {
    match ent.kind() {
        AnyEntKind::Design(
            Design::Package(_, region)
            | Design::PackageInstance(region)
            | Design::InterfacePackageInstance(_, region),
        ) => Some(region),
        _ => None,
    }
}

struct ScopeSearcher {
    cursor: Position,
    /// The design unit around the cursor
    design: Option<EntityId>,
    /// The last design unit that starts before the cursor, and where it starts
    preceding: Option<(Position, EntityId)>,
    /// The declarations of the subprogram bodies around the cursor, outermost first
    locals: Vec<EntityId>,
}

impl ScopeSearcher {
    fn design_unit(&mut self, pos: SrcPos, id: Option<EntityId>) {
        if pos.contains(self.cursor) {
            self.design = id;
        } else if let Some(id) = id {
            // The design units of a file are searched in no particular order
            let start = pos.start();
            let is_later = self.preceding.is_none_or(|(other, _)| other < start);
            if start <= self.cursor && is_later {
                self.preceding = Some((start, id));
            }
        }
    }
}

impl Searcher for ScopeSearcher {
    fn search_decl(&mut self, ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        match &decl.ast {
            DeclarationItem::Entity(unit) => {
                self.design_unit(unit.get_pos(ctx), unit.ident.decl.get())
            }
            DeclarationItem::Architecture(unit) => {
                self.design_unit(unit.get_pos(ctx), unit.ident.decl.get())
            }
            DeclarationItem::Package(unit) => {
                self.design_unit(unit.get_pos(ctx), unit.ident.decl.get())
            }
            DeclarationItem::PackageBody(unit) => {
                self.design_unit(unit.get_pos(ctx), unit.ident.decl.get())
            }
            DeclarationItem::Subprogram(body) if body.get_pos(ctx).contains(self.cursor) => {
                self.locals.extend(
                    body.declarations
                        .iter()
                        .flat_map(|decl| decl.item.declarations()),
                );
            }
            _ => {}
        }
        NotFinished
    }
}

/// Source text of declarations, by the id of the declared entity
#[derive(Default)]
struct Texts {
    formals: FnvHashMap<EntityId, String>,
    return_types: FnvHashMap<EntityId, String>,
}

impl Texts {
    /// Read the declarations with one pass over each declaring file.
    fn new(root: &DesignRoot, callees: &[Callee<'_>]) -> Self {
        let mut wanted: FnvHashMap<Source, TextSearcher> = FnvHashMap::default();
        let mut want = |ent: EntRef<'_>, function: bool| {
            let declared = declared(ent);
            if let Some(source) = declared.source.as_ref() {
                let searcher = wanted.entry(source.clone()).or_default();
                if function {
                    searcher.functions.insert(declared.id());
                } else {
                    searcher.formals.insert(declared.id());
                }
            }
        };
        for callee in callees {
            for formal in callee.formals.iter() {
                want(formal, false);
            }
            if let Some(function) = callee.function {
                want(function.inner(), true);
            }
        }
        let mut texts = Texts::default();
        for (source, mut searcher) in wanted {
            let _ = root.search_source(&source, &mut searcher);
            texts.formals.extend(searcher.texts.formals);
            texts.return_types.extend(searcher.texts.return_types);
        }
        texts
    }

    fn formal(&self, formal: EntRef<'_>) -> String {
        if let Some(text) = self.formals.get(&declared(formal).id()) {
            return text.clone();
        }
        // No declaration to show, as for the formals of implicit subprograms
        let type_mark = InterfaceEnt::from_any(formal)
            .and_then(|ent| ent.type_mark())
            .map(|typ| EntRef::from(typ).designator().to_string());
        match (formal.designator(), type_mark) {
            (Designator::Anonymous(_), Some(type_mark)) => type_mark,
            (designator, Some(type_mark)) => format!("{designator} : {type_mark}"),
            (designator, None) => designator.to_string(),
        }
    }

    fn return_type(&self, function: OverloadedEnt<'_>) -> Option<String> {
        if let Some(text) = self.return_types.get(&declared(function.inner()).id()) {
            return Some(text.clone());
        }
        let return_type = function.return_type()?;
        Some(EntRef::from(return_type).designator().to_string())
    }
}

/// What an instance has is declared by the uninstantiated unit
fn declared<'a>(ent: EntRef<'a>) -> EntRef<'a> {
    match ent.related {
        Related::InstanceOf(declared) => declared,
        _ => ent,
    }
}

/// Collects the texts of the wanted formals and of the return types of the wanted functions
#[derive(Default)]
struct TextSearcher {
    formals: FnvHashSet<EntityId>,
    functions: FnvHashSet<EntityId>,
    texts: Texts,
}

impl Searcher for TextSearcher {
    fn search_decl(&mut self, _ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        let Some(id) = decl.ent_id() else {
            return NotFinished;
        };
        if self.functions.remove(&id) {
            let specification = match &decl.ast {
                DeclarationItem::SubprogramDecl(specification) => Some(*specification),
                DeclarationItem::Subprogram(body) => Some(&body.specification),
                _ => None,
            };
            if let Some(SubprogramSpecification::Function(function)) = specification {
                self.texts
                    .return_types
                    .insert(id, one_line(&function.return_type.to_string()));
            }
        }
        if self.formals.remove(&id) {
            let text = match &decl.ast {
                // One declaration can declare several formals: `a, b : in bit`
                DeclarationItem::InterfaceObject(object) => object
                    .idents
                    .iter()
                    .find(|ident| ident.decl.get() == Some(id))
                    .map(|ident| format!("{}{ident} : {}", class_prefix(object), object.mode)),
                _ => None,
            }
            .unwrap_or_else(|| decl.ast.to_string());
            self.texts.formals.insert(id, one_line(&text));
        }
        if self.formals.is_empty() && self.functions.is_empty() {
            Finished(Found)
        } else {
            NotFinished
        }
    }
}

fn one_line(text: &str) -> String {
    let text = text.split_whitespace().join(" ");
    text.trim_end_matches(';').trim_end().to_owned()
}

/// The class of a parameter, unless it is the default
fn class_prefix(object: &InterfaceObjectDeclaration) -> &'static str {
    match (&object.list_type, &object.mode) {
        (InterfaceType::Parameter, ModeIndication::Simple(mode)) => match mode.class {
            ObjectClass::Signal => "signal ",
            ObjectClass::Variable | ObjectClass::SharedVariable => "variable ",
            ObjectClass::Constant => "",
        },
        _ => "",
    }
}

fn to_signature_help(
    root: &DesignRoot,
    callees: &[Callee<'_>],
    resolved: Option<usize>,
    arguments: &Arguments<'_>,
) -> SignatureHelp {
    let texts = Texts::new(root, callees);
    let active: Vec<_> = callees
        .iter()
        .map(|callee| arguments.active_formal(&callee.formals))
        .collect();
    // Without a result from the analysis, prefer a signature that the arguments fit
    let active_signature = resolved
        .or_else(|| active.iter().position(Option::is_some))
        .unwrap_or(0);
    let signatures = callees
        .iter()
        .zip(active)
        .map(|(callee, active)| to_signature(callee, active, &texts))
        .collect();
    SignatureHelp {
        signatures,
        active_signature,
    }
}

fn to_signature(callee: &Callee<'_>, active: Option<usize>, texts: &Texts) -> SignatureInformation {
    let shown = shown_formals(callee.formals.len(), active);
    let mut label = callee.prefix.clone();
    let mut parameters = Vec::with_capacity(shown.len());
    if shown.start > 0 {
        label.push_str("...; ");
    }
    for idx in shown.clone() {
        if idx > shown.start {
            label.push_str("; ");
        }
        let start = utf16_len(&label);
        label.push_str(&texts.formal(callee.formals[idx]));
        parameters.push(start..utf16_len(&label));
    }
    if shown.end < callee.formals.len() {
        label.push_str("; ...");
    }
    label.push_str(callee.suffix);
    if let Some(return_type) = callee.function.and_then(|ent| texts.return_type(ent)) {
        label.push_str(" return ");
        label.push_str(&return_type);
    }
    SignatureInformation {
        label,
        parameters,
        active_parameter: active.map(|active| active - shown.start),
    }
}

/// The formals to show of a list of `len`: all of a short list,
/// otherwise the ones around the active formal.
fn shown_formals(len: usize, active: Option<usize>) -> Range<usize> {
    if len <= MAX_FORMALS {
        return 0..len;
    }
    let end = (active.unwrap_or(0) + WINDOW / 2 + 1).clamp(WINDOW, len);
    end - WINDOW..end
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tests::LibraryBuilder;
    use crate::syntax::test::Code;
    use pretty_assertions::assert_eq;

    const PKG: &str = "\
package pkg is
  function add(a : integer; b : integer := 0) return integer;
  function add(x, y : boolean) return boolean;
  procedure send(signal clk : in bit; data : in integer; variable done : out boolean);
  function now_or_never return boolean;
  type arr_t is array (natural range <>) of integer;
  constant arr : arr_t(0 to 3) := (others => 0);
end package;
";

    /// Signature help at the end of the first occurrence of `after`
    fn help_after(builder: &LibraryBuilder, code: &Code, after: &str) -> Option<SignatureHelp> {
        let (root, _) = builder.get_analyzed_root();
        signature_help(&root, code.source(), code.s1(after).end(), None)
    }

    /// The label of the active signature and its active formal
    fn active(help: &SignatureHelp) -> (&str, Option<&str>) {
        let signature = &help.signatures[help.active_signature];
        let formal = signature
            .active_parameter
            .map(|idx| &signature.label[signature.parameters[idx].clone()]);
        (&signature.label, formal)
    }

    fn labels(help: &SignatureHelp) -> Vec<&str> {
        help.signatures
            .iter()
            .map(|signature| signature.label.as_str())
            .collect()
    }

    /// An architecture that uses `PKG`, with `statements` in a process
    fn in_process(builder: &mut LibraryBuilder, statements: &str) -> Code {
        builder.code("libname", PKG);
        builder.code(
            "libname",
            &format!(
                "\
use work.pkg.all;

entity ent is
end entity;

architecture a of ent is
  signal clk : bit;
  signal i : integer;
  signal ok : boolean;
begin
  main : process
    variable v : integer;
    variable done : boolean;
  begin
{statements}
    wait;
  end process;
end architecture;
"
            ),
        )
    }

    #[test]
    fn positional_call_follows_the_commas() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    v := add(1, 2);");
        let help = help_after(&builder, &code, "add(").unwrap();
        assert_eq!(
            active(&help),
            (
                "function add(a : integer; b : integer := 0) return integer",
                Some("a : integer")
            )
        );
        let help = help_after(&builder, &code, "add(1,").unwrap();
        assert_eq!(active(&help).1, Some("b : integer := 0"));
        // Before the parenthesis and after the call
        assert_eq!(help_after(&builder, &code, "v := add"), None);
        assert_eq!(help_after(&builder, &code, "add(1, 2)"), None);
    }

    #[test]
    fn all_overloads_are_listed_with_the_resolved_one_active() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    ok <= add(true, false);");
        let help = help_after(&builder, &code, "add(true,").unwrap();
        assert_eq!(
            labels(&help),
            vec![
                "function add(a : integer; b : integer := 0) return integer",
                "function add(x : boolean; y : boolean) return boolean",
            ]
        );
        assert_eq!(
            active(&help),
            (
                "function add(x : boolean; y : boolean) return boolean",
                Some("y : boolean")
            )
        );
    }

    #[test]
    fn named_association_selects_the_formal() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    v := add(b => 2, a => 1);");
        let help = help_after(&builder, &code, "add(b =>").unwrap();
        assert_eq!(active(&help).1, Some("b : integer := 0"));
        // Nothing typed after a named association
        let help = help_after(&builder, &code, "add(b => 2,").unwrap();
        assert_eq!(active(&help).1, None);
        let help = help_after(&builder, &code, "add(b => 2, a").unwrap();
        assert_eq!(active(&help).1, Some("a : integer"));
        let help = help_after(&builder, &code, "add(b => 2, a => 1").unwrap();
        assert_eq!(active(&help).1, Some("a : integer"));
    }

    #[test]
    fn the_innermost_call_wins() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    v := add(1, add(2, (3 + 4), 5));");
        let help = help_after(&builder, &code, "add(1, add(").unwrap();
        assert_eq!(active(&help).1, Some("a : integer"));
        // A parenthesis that is not a call belongs to the enclosing call
        let help = help_after(&builder, &code, "add(2, (3").unwrap();
        assert_eq!(active(&help).1, Some("b : integer := 0"));
        // The commas inside it are not counted
        let help = help_after(&builder, &code, "add(2, (3 + 4), 5").unwrap();
        assert_eq!(active(&help).1, None);
    }

    #[test]
    fn procedure_call_shows_the_classes() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    send(clk, 1, done);");
        let help = help_after(&builder, &code, "send(clk, 1,").unwrap();
        assert_eq!(
            active(&help),
            (
                "procedure send(signal clk : in bit; data : in integer; variable done : out boolean)",
                Some("variable done : out boolean")
            )
        );
    }

    #[test]
    fn statement_that_does_not_parse() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    v := add(1, ");
        let help = help_after(&builder, &code, "add(1,").unwrap();
        assert_eq!(labels(&help).len(), 2);
        assert_eq!(
            active(&help),
            (
                "function add(a : integer; b : integer := 0) return integer",
                Some("b : integer := 0")
            )
        );

        // Only one overload has a formal with this name
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    ok <= add(y => ");
        let help = help_after(&builder, &code, "add(y =>").unwrap();
        assert_eq!(active(&help).1, Some("y : boolean"));

        // A selected name
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    send(clk, work.pkg.add(");
        let help = help_after(&builder, &code, "work.pkg.add(").unwrap();
        assert_eq!(labels(&help).len(), 2);
        assert_eq!(active(&help).1, Some("a : integer"));
        let help = help_after(&builder, &code, "send(clk,").unwrap();
        assert_eq!(active(&help).1, Some("data : in integer"));
    }

    #[test]
    fn subprogram_of_the_architecture() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            "\
entity ent is
end entity;

architecture a of ent is
  function local(value : bit) return bit is
  begin
    return value;
  end function;
  signal s : bit;
begin
  s <= local(
end architecture;
",
        );
        let help = help_after(&builder, &code, "<= local(").unwrap();
        assert_eq!(
            active(&help),
            (
                "function local(value : bit) return bit",
                Some("value : bit")
            )
        );
    }

    #[test]
    fn not_a_call() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(
            &mut builder,
            "    v := arr(1);\n    v := integer(2.0);\n    ok <= now_or_never;\n    v := undeclared(3",
        );
        assert_eq!(help_after(&builder, &code, "arr("), None);
        assert_eq!(help_after(&builder, &code, "integer("), None);
        assert_eq!(help_after(&builder, &code, "undeclared("), None);

        // Interface lists
        let mut builder = LibraryBuilder::new();
        let code = builder.code("libname", PKG);
        assert_eq!(help_after(&builder, &code, "function add("), None);
        assert_eq!(
            help_after(&builder, &code, "procedure send(signal clk : in bit;"),
            None
        );
        let code = builder.code("libname", UART);
        assert_eq!(help_after(&builder, &code, "generic ("), None);
        assert_eq!(help_after(&builder, &code, "port (\n    clk,"), None);
        // An attribute and a qualified expression
        let mut builder = LibraryBuilder::new();
        let code = in_process(
            &mut builder,
            "    report integer'image(v);\n    v := integer'(1);",
        );
        assert_eq!(help_after(&builder, &code, "image("), None);
        assert_eq!(help_after(&builder, &code, "integer'("), None);
    }

    #[test]
    fn concurrent_procedure_call() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", PKG);
        let code = builder.code(
            "libname",
            "\
use work.pkg.all;

entity ent is
end entity;

architecture a of ent is
  signal clk : bit;
begin
  check : send(clk,
end architecture;
",
        );
        let help = help_after(&builder, &code, "send(clk,").unwrap();
        assert_eq!(active(&help).1, Some("data : in integer"));
    }

    #[test]
    fn method_of_a_protected_type() {
        let mut builder = LibraryBuilder::new();
        let code = builder.code(
            "libname",
            "\
package counters is
  type counter_t is protected
    procedure increment(amount : integer);
    procedure increment(amount : integer; times : natural);
  end protected;
end package;

package body counters is
  type counter_t is protected body
    variable count : integer := 0;
    procedure increment(amount : integer) is
    begin
      count := count + amount;
    end procedure;
    procedure increment(amount : integer; times : natural) is
    begin
      count := count + amount * times;
    end procedure;
  end protected body;
end package body;

use work.counters.all;

entity ent is
end entity;

architecture a of ent is
  shared variable counter : counter_t;
begin
  main : process
  begin
    counter.increment(1, 2);
    wait;
  end process;
end architecture;
",
        );
        // Found through the analysis only, which gives the one overload it selected
        let help = help_after(&builder, &code, "counter.increment(1,").unwrap();
        assert_eq!(
            active(&help),
            (
                "procedure increment(amount : integer; times : natural)",
                Some("times : natural")
            )
        );
    }

    #[test]
    fn implicit_subprogram() {
        let mut builder = LibraryBuilder::new();
        let code = in_process(&mut builder, "    report to_string(v);");
        let help = help_after(&builder, &code, "to_string(").unwrap();
        let (label, formal) = active(&help);
        let lower_case = label.to_lowercase();
        assert!(lower_case.starts_with("function to_string("), "{label}");
        assert!(lower_case.ends_with(") return string"), "{label}");
        assert!(formal.is_some(), "{label}");
    }

    const UART: &str = "\
entity uart is
  generic (
    width : natural := 8;
    parity : boolean
  );
  port (
    clk, rst : in bit;
    data : out bit_vector(width - 1 downto 0)
  );
end entity;

architecture a of uart is
begin
end architecture;
";

    fn instantiation(builder: &mut LibraryBuilder, instance: &str) -> Code {
        builder.code("libname", UART);
        builder.code(
            "libname",
            &format!(
                "\
entity top is
end entity;

architecture a of top is
  component uart is
    generic (
      width : natural := 8
    );
    port (
      clk : in bit;
      data : out bit_vector(width - 1 downto 0)
    );
  end component;
  signal clk, rst : bit;
  signal data : bit_vector(7 downto 0);
begin
{instance}
end architecture;
"
            ),
        )
    }

    #[test]
    fn entity_instantiation() {
        let mut builder = LibraryBuilder::new();
        let code = instantiation(
            &mut builder,
            "\
  inst : entity work.uart(a)
    generic map (
      parity => true
    )
    port map (
      clk => clk,
      rst => rst,
      data(3 downto 0) => data(3 downto 0)
    );",
        );
        let help = help_after(&builder, &code, "generic map (").unwrap();
        assert_eq!(
            active(&help),
            (
                "entity uart generic (width : natural := 8; parity : boolean)",
                Some("width : natural := 8")
            )
        );
        let help = help_after(&builder, &code, "parity =>").unwrap();
        assert_eq!(active(&help).1, Some("parity : boolean"));

        let help = help_after(&builder, &code, "port map (").unwrap();
        assert_eq!(
            active(&help),
            (
                format!("entity uart port ({UART_PORTS})").as_str(),
                Some("clk : in bit")
            )
        );
        let help = help_after(&builder, &code, "rst =>").unwrap();
        assert_eq!(active(&help).1, Some("rst : in bit"));
        let help = help_after(&builder, &code, "data(3 downto 0) =>").unwrap();
        assert_eq!(
            active(&help).1,
            Some("data : out bit_vector(width - 1 downto 0)")
        );
    }

    #[test]
    fn component_instantiation() {
        let mut builder = LibraryBuilder::new();
        let code = instantiation(
            &mut builder,
            "  inst : uart\n    generic map (width => 8)\n    port map (clk, data);",
        );
        let help = help_after(&builder, &code, "port map (clk,").unwrap();
        assert_eq!(
            active(&help),
            (
                "component uart port (clk : in bit; data : out bit_vector(width - 1 downto 0))",
                Some("data : out bit_vector(width - 1 downto 0)")
            )
        );
        let help = help_after(&builder, &code, "generic map (").unwrap();
        assert_eq!(
            active(&help),
            (
                "component uart generic (width : natural := 8)",
                Some("width : natural := 8")
            )
        );
    }

    const UART_PORTS: &str =
        "clk : in bit; rst : in bit; data : out bit_vector(width - 1 downto 0)";

    #[test]
    fn instantiation_that_does_not_parse() {
        // Without a closing parenthesis the parser drops the statement
        for instance in [
            "  inst : entity work.uart(a)\n    generic map (parity => true)\n    port map (clk => clk, rst =>",
            "  inst : entity work.uart\n    port map (clk => clk, rst =>",
        ] {
            let mut builder = LibraryBuilder::new();
            let code = instantiation(&mut builder, instance);
            let help = help_after(&builder, &code, "clk => clk, rst =>").unwrap();
            assert_eq!(
                active(&help),
                (
                    format!("entity uart port ({UART_PORTS})").as_str(),
                    Some("rst : in bit")
                ),
                "{instance}"
            );
        }

        // The component of the architecture has no port `rst`
        for instance in [
            "  inst : component uart\n    port map (clk => clk, rst =>",
            "  inst : uart port map (clk => clk, rst =>",
        ] {
            let mut builder = LibraryBuilder::new();
            let code = instantiation(&mut builder, instance);
            let help = help_after(&builder, &code, "clk => clk, rst =>").unwrap();
            assert_eq!(
                active(&help),
                (
                    "component uart port (clk : in bit; data : out bit_vector(width - 1 downto 0))",
                    None
                ),
                "{instance}"
            );
        }

        let mut builder = LibraryBuilder::new();
        let code = instantiation(&mut builder, "  inst : entity work.uart generic map (");
        let help = help_after(&builder, &code, "generic map (").unwrap();
        assert_eq!(
            active(&help).0,
            "entity uart generic (width : natural := 8; parity : boolean)"
        );
    }

    #[test]
    fn instantiation_that_does_not_parse_in_an_architecture_that_does() {
        let mut builder = LibraryBuilder::new();
        let code = instantiation(
            &mut builder,
            "  inst : uart port map (clk => clk, data =>\n  rst <= not rst;",
        );
        let help = help_after(&builder, &code, "clk => clk, data =>").unwrap();
        assert_eq!(
            active(&help),
            (
                "component uart port (clk : in bit; data : out bit_vector(width - 1 downto 0))",
                Some("data : out bit_vector(width - 1 downto 0)")
            )
        );
    }

    #[test]
    fn file_with_nothing_that_parses() {
        let mut builder = LibraryBuilder::new();
        builder.code("libname", UART);
        let code = builder.code(
            "libname",
            "architecture a of top is\nbegin\n  inst : entity work.uart port map (",
        );
        let help = help_after(&builder, &code, "port map (").unwrap();
        assert_eq!(active(&help).0, format!("entity uart port ({UART_PORTS})"));

        // Two libraries have an entity with this name
        builder.code("other", UART);
        assert_eq!(help_after(&builder, &code, "port map ("), None);
    }

    #[test]
    fn package_instantiation() {
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "\
package gpkg is
  generic (
    type element_t;
    depth : positive := 16
  );
end package;
",
        );
        let code = builder.code(
            "libname",
            "\
package ipkg is new work.gpkg
  generic map (element_t => bit, depth => 4);
",
        );
        let help = help_after(&builder, &code, "depth =>").unwrap();
        assert_eq!(
            active(&help),
            (
                "package gpkg generic (type element_t; depth : positive := 16)",
                Some("depth : positive := 16")
            )
        );

        // Without the closing parenthesis
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            "package gpkg is\n  generic (depth : positive := 16);\nend package;\n",
        );
        let code = builder.code("libname", "package ipkg is new work.gpkg generic map (");
        let help = help_after(&builder, &code, "generic map (").unwrap();
        assert_eq!(
            active(&help),
            (
                "package gpkg generic (depth : positive := 16)",
                Some("depth : positive := 16")
            )
        );
    }

    #[test]
    fn long_lists_show_the_formals_around_the_active_one() {
        let ports = (0..25)
            .map(|idx| format!("p{idx} : in bit"))
            .join(";\n    ");
        let mut builder = LibraryBuilder::new();
        builder.code(
            "libname",
            &format!("entity wide is\n  port (\n    {ports}\n  );\nend entity;\n"),
        );
        let code = builder.code(
            "libname",
            "\
entity top is
end entity;

architecture a of top is
  signal s : bit;
begin
  inst : entity work.wide
    port map (p12 => s, p0 => s, p24 => s, others => s, unknown
end architecture;
",
        );
        let help = help_after(&builder, &code, "p12 =>").unwrap();
        assert_eq!(
            active(&help),
            (
                "entity wide port (...; p9 : in bit; p10 : in bit; p11 : in bit; p12 : in bit; \
                 p13 : in bit; p14 : in bit; p15 : in bit; ...)",
                Some("p12 : in bit")
            )
        );
        assert_eq!(help.signatures[0].parameters.len(), WINDOW);

        let help = help_after(&builder, &code, "p0 =>").unwrap();
        let (label, formal) = active(&help);
        assert!(
            label.starts_with("entity wide port (p0 : in bit; "),
            "{label}"
        );
        assert!(label.ends_with("; p6 : in bit; ...)"), "{label}");
        assert_eq!(formal, Some("p0 : in bit"));

        let help = help_after(&builder, &code, "p24 =>").unwrap();
        let (label, formal) = active(&help);
        assert!(
            label.starts_with("entity wide port (...; p18 : in bit; "),
            "{label}"
        );
        assert!(label.ends_with("; p24 : in bit)"), "{label}");
        assert_eq!(formal, Some("p24 : in bit"));

        // Without an active formal the list starts at the top
        let help = help_after(&builder, &code, "unknown").unwrap();
        let (label, formal) = active(&help);
        assert!(
            label.starts_with("entity wide port (p0 : in bit; "),
            "{label}"
        );
        assert_eq!(formal, None);
    }

    #[test]
    fn offsets_count_utf16_code_units() {
        assert_eq!(utf16_len("a\u{e9}"), 2);
        assert_eq!(utf16_len("\u{1f4a3}"), 2);
    }

    /// A file that the parser gave up on, as it does for text between design units:
    /// none of its design units is analysed
    fn file_without_units(builder: &mut LibraryBuilder, context: &str, statement: &str) -> Code {
        builder.code("libname", PKG);
        builder.code("libname", UART);
        builder.snippet(&format!(
            "\
{context}

entity ent is
end entity;

architecture a of ent is
  signal clk, rst : bit;
  signal v : integer;
begin
  {statement}
end architecture;

psl property p;
"
        ))
    }

    #[test]
    fn use_clauses_stand_in_when_no_design_unit_is_analysed() {
        let mut builder = LibraryBuilder::new();
        let code = file_without_units(&mut builder, "use work.pkg.all;", "v <= add(1, 2);");
        let help = help_after(&builder, &code, "add(1,").unwrap();
        assert_eq!(labels(&help).len(), 2);
        assert_eq!(active(&help).1, Some("b : integer := 0"));

        // One name of the package, and a name that is not used
        let mut builder = LibraryBuilder::new();
        let code = file_without_units(
            &mut builder,
            "library libname;\nuse libname.pkg.arr, libname.pkg.add;",
            "v <= add(1, 2);\n  send(clk, 1);",
        );
        let help = help_after(&builder, &code, "add(1,").unwrap();
        assert_eq!(active(&help).1, Some("b : integer := 0"));
        assert_eq!(help_after(&builder, &code, "send(clk,"), None);

        // Nothing is used
        let mut builder = LibraryBuilder::new();
        let code = file_without_units(&mut builder, "", "v <= add(1, 2);");
        assert_eq!(help_after(&builder, &code, "add(1,"), None);

        // The standard package is always visible
        let mut builder = LibraryBuilder::new();
        let code = file_without_units(&mut builder, "", "v <= to_string(v);");
        let help = help_after(&builder, &code, "to_string(").unwrap();
        assert!(active(&help)
            .0
            .to_lowercase()
            .starts_with("function to_string("));
    }

    #[test]
    fn library_of_the_file_stands_in_for_work() {
        let mut builder = LibraryBuilder::new();
        let code = file_without_units(
            &mut builder,
            "",
            "inst : entity work.uart port map (clk => clk, rst => rst);",
        );
        // Another library has an entity with the same name
        builder.code("other", UART);
        assert_eq!(help_after(&builder, &code, "rst =>"), None);

        let (root, _) = builder.get_analyzed_root();
        let library = root.symbol_utf8("libname");
        let cursor = code.s1("rst =>").end();
        let help = signature_help(&root, code.source(), cursor, Some(&library)).unwrap();
        assert_eq!(
            active(&help),
            (
                format!("entity uart port ({UART_PORTS})").as_str(),
                Some("rst : in bit")
            )
        );
    }
}
