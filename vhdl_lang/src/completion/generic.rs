// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2024, Olof Kraigher olof.kraigher@gmail.com
use crate::ast::search::{
    DeclarationItem, Finished, Found, FoundDeclaration, NotFinished, SearchState, Searcher,
};
use crate::ast::token_range::WithTokenSpan;
use crate::ast::{ArchitectureBody, ConcurrentStatement, Declaration, Designator, GenerateBody};
use crate::completion::entity_instantiation::get_visible_entities_from_architecture;
use crate::completion::libraries::list_all_libraries;
use crate::completion::region::{completion_items_from_region, named_entities_to_completion_item};
use crate::data::Symbol;
use crate::named_entity::{DesignEnt, Visibility};
use crate::signature_help::{package_region, Scope};
use crate::syntax::Kind;
use crate::{
    AnyEntKind, CompletionItem, Design, EntityId, HasTokenSpan, Position, Source, Token,
    TokenAccess, TokenId, TokenSpan,
};
use fnv::FnvHashSet;
use itertools::{chain, Itertools};
use vhdl_lang::analysis::DesignRoot;

/// The names that are visible at the cursor.
///
/// `tokens` are the tokens before the cursor and `library` is the library of the
/// file. They tell what is visible when no design unit around the cursor was analysed.
pub(crate) fn generic_completions<'a>(
    root: &'a DesignRoot,
    cursor: Position,
    source: &Source,
    tokens: &[Token],
    library: Option<&Symbol>,
) -> Vec<CompletionItem<'a>> {
    let mut searcher = CompletionSearcher::new(cursor, root);
    searcher.last_token = tokens.last().map(|token| token.pos.start());
    let _ = root.search_source(source, &mut searcher);
    if !searcher.in_design {
        let scope = Scope::at(root, source, cursor, tokens, library);
        searcher.completions.extend(scope_completions(root, &scope));
    }
    searcher.completions
}

/// What a cursor sees that is in no design unit that was analysed: the design
/// unit before it, the primary unit of the unit it is in and the packages that
/// the file uses before it.
fn scope_completions<'a>(root: &'a DesignRoot, scope: &Scope<'a>) -> Vec<CompletionItem<'a>> {
    let mut items = Vec::new();
    for ent in scope.designs() {
        if let AnyEntKind::Design(design) = ent.kind() {
            items.extend(visible_entities_from(root, design));
        }
    }
    for (package, name) in scope.used() {
        let Some(region) = package_region(package) else {
            continue;
        };
        match name {
            Some(name) => items.extend(
                region
                    .lookup_immediate(&Designator::Identifier(name.clone()))
                    .map(|named| named_entities_to_completion_item(root, named)),
            ),
            None => items.extend(completion_items_from_region(root, region)),
        }
    }
    items.extend(list_all_libraries(root));

    // A package is often visible in more than one way
    let mut ids: FnvHashSet<EntityId> = FnvHashSet::default();
    let mut overloaded: FnvHashSet<Designator> = FnvHashSet::default();
    items.retain(|item| match item {
        CompletionItem::Simple(ent) | CompletionItem::Instantiation(ent, _) => ids.insert(ent.id()),
        CompletionItem::Overloaded(designator, _) => overloaded.insert(designator.clone()),
        _ => true,
    });
    items
}

/// This is the most general-purpose completion provider.
/// This provider publishes all visible symbols reachable from some context.
/// This will, among other things produce many "non-regular" symbols, such as
/// operator symbols or specific characters. If possible,
/// this searcher should therefore be avoided in favor of a more specific completion provider.
struct CompletionSearcher<'a> {
    root: &'a DesignRoot,
    cursor: Position,
    completions: Vec<CompletionItem<'a>>,
    /// Whether the cursor is in a design unit that was analysed
    in_design: bool,
    /// Where the last token before the cursor starts
    last_token: Option<Position>,
}

impl<'a> CompletionSearcher<'a> {
    pub fn new(cursor: Position, design_root: &'a DesignRoot) -> CompletionSearcher<'a> {
        CompletionSearcher {
            root: design_root,
            cursor,
            completions: Vec::new(),
            in_design: false,
            last_token: None,
        }
    }
}

impl CompletionSearcher<'_> {
    /// Whether the cursor is in the tokens of `span`, or behind them when they
    /// are not finished. What has no `end` yet ends with the last token that
    /// was typed, and what is typed next belongs to it.
    fn is_at_cursor(&self, ctx: &dyn TokenAccess, span: TokenSpan) -> bool {
        let pos = span.get_pos(ctx);
        if pos.contains(self.cursor) {
            return true;
        }
        let is_finished = ctx.index(span.end_token).kind == Kind::SemiColon;
        // No token is between the span and the cursor
        let is_last = self.last_token.is_some_and(|start| pos.contains(start));
        !is_finished && is_last && pos.start() <= self.cursor
    }

    /// Add entity instantiation completions that are visible from within an architecture body
    fn add_entity_instantiations(&mut self, body: &ArchitectureBody) {
        let Some(ent_id) = body.ident.decl.get() else {
            return;
        };
        let Some(ent) = DesignEnt::from_any(self.root.get_ent(ent_id)) else {
            return;
        };
        self.completions
            .extend(get_visible_entities_from_architecture(self.root, &ent));
    }

    /// Add what is declared where the cursor is, which no region gives
    fn add_declarations(&mut self, declarations: &[WithTokenSpan<Declaration>]) {
        self.completions.extend(
            declarations
                .iter()
                .flat_map(|decl| decl.item.declarations())
                .map(|id| CompletionItem::Simple(self.root.get_ent(id))),
        );
    }
}

/// The declarations of a process or block, or of the generate body that the cursor is in.
fn statement_declarations<'a>(
    statement: &'a ConcurrentStatement,
    ctx: &dyn TokenAccess,
    cursor: Position,
) -> &'a [WithTokenSpan<Declaration>] {
    // The last of the bodies that starts before the cursor
    fn body_at<'a>(
        bodies: impl Iterator<Item = (TokenId, &'a GenerateBody)>,
        ctx: &dyn TokenAccess,
        cursor: Position,
    ) -> Option<&'a GenerateBody> {
        bodies
            .filter(|(start, _)| ctx.get_pos(*start).start() <= cursor)
            .last()
            .map(|(_, body)| body)
    }
    let body = match statement {
        ConcurrentStatement::Process(process) => return &process.decl,
        ConcurrentStatement::Block(block) => return &block.decl,
        ConcurrentStatement::ForGenerate(generate) => Some(&generate.body),
        ConcurrentStatement::IfGenerate(generate) => {
            let conds = &generate.conds;
            let bodies = conds
                .conditionals
                .iter()
                .map(|cond| (cond.condition.span.start_token, &cond.item))
                .chain(conds.else_item.iter().map(|(body, token)| (*token, body)));
            body_at(bodies, ctx, cursor)
        }
        ConcurrentStatement::CaseGenerate(generate) => {
            let bodies = generate.sels.alternatives.iter().filter_map(|alternative| {
                let choice = alternative.choices.first()?;
                Some((choice.span.start_token, &alternative.item))
            });
            body_at(bodies, ctx, cursor)
        }
        _ => None,
    };
    body.and_then(|body| body.decl.as_ref())
        .map(|(decl, _)| &decl[..])
        .unwrap_or_default()
}

impl Searcher for CompletionSearcher<'_> {
    fn search_decl(&mut self, ctx: &dyn TokenAccess, decl: FoundDeclaration<'_>) -> SearchState {
        let ent_id = match &decl.ast {
            DeclarationItem::Entity(ent_decl) => {
                if !self.is_at_cursor(ctx, ent_decl.span()) {
                    return NotFinished;
                }
                ent_decl.ident.decl.get()
            }
            DeclarationItem::Architecture(body) => {
                if !self.is_at_cursor(ctx, body.span()) {
                    return NotFinished;
                }
                if self.is_at_cursor(ctx, body.statement_span()) {
                    self.add_entity_instantiations(body);
                }
                body.ident.decl.get()
            }
            DeclarationItem::Package(package) => {
                if !self.is_at_cursor(ctx, package.span()) {
                    return NotFinished;
                }
                package.ident.decl.get()
            }
            DeclarationItem::PackageBody(package) => {
                if !self.is_at_cursor(ctx, package.span()) {
                    return NotFinished;
                }
                package.ident.decl.get()
            }
            DeclarationItem::Subprogram(subprogram) => {
                if self.is_at_cursor(ctx, subprogram.span()) {
                    self.add_declarations(&subprogram.declarations);
                }
                return NotFinished;
            }
            DeclarationItem::ConcurrentStatement(statement) => {
                let statement = &statement.statement;
                if self.is_at_cursor(ctx, statement.span) {
                    self.add_declarations(statement_declarations(
                        &statement.item,
                        ctx,
                        self.cursor,
                    ));
                    if let ConcurrentStatement::ForGenerate(generate) = &statement.item {
                        let index = generate.index_name.decl.get();
                        self.completions
                            .extend(index.map(|id| CompletionItem::Simple(self.root.get_ent(id))));
                    }
                }
                return NotFinished;
            }
            _ => return NotFinished,
        };
        let Some(ent_id) = ent_id else {
            return Finished(Found);
        };
        let Some(ent) = DesignEnt::from_any(self.root.get_ent(ent_id)) else {
            return Finished(Found);
        };
        self.in_design = true;
        self.completions
            .extend(visible_entities_from(self.root, ent.kind()));
        NotFinished
    }
}

fn visible_entities_from<'a>(
    root: &'a DesignRoot,
    design: &'a Design<'a>,
) -> Vec<CompletionItem<'a>> {
    use Design::*;
    match design {
        Entity(visibility, region)
        | UninstPackage(visibility, region)
        | Architecture(visibility, region, _)
        | Package(visibility, region)
        | PackageBody(visibility, region) => chain(
            completion_items_from_region(root, region),
            completion_items_from_visibility(root, visibility),
        )
        .collect_vec(),
        PackageInstance(region) | InterfacePackageInstance(_, region) | Context(region) => {
            completion_items_from_region(root, region).collect_vec()
        }
        Configuration => vec![],
    }
}

fn completion_items_from_visibility<'a>(
    root: &'a DesignRoot,
    visibility: &'a Visibility<'a>,
) -> impl Iterator<Item = CompletionItem<'a>> {
    visibility
        .visible()
        .unique()
        .map(CompletionItem::Simple)
        .chain(
            visibility.all_in_region().flat_map(|visible_region| {
                completion_items_from_region(root, visible_region.region())
            }),
        )
}

#[cfg(test)]
mod tests {
    use crate::analysis::tests::LibraryBuilder;
    use crate::{list_completion_options, CompletionItem};

    /// The names that are offered at the end of each occurrence of `at`.
    fn complete_at(code: &str, at: &str) -> Vec<Vec<String>> {
        let mut builder = LibraryBuilder::new();
        let occurrences = code.matches(at).count();
        let code = builder.code("libname", code);
        let (root, diagnostics) = builder.get_analyzed_root();
        assert_eq!(diagnostics, vec![]);
        (1..=occurrences)
            .map(|occurrence| {
                let cursor = code.s(at, occurrence).end();
                list_completion_options(&root, code.source(), cursor, None)
                    .into_iter()
                    .filter_map(|item| match item {
                        CompletionItem::Simple(ent) => Some(ent.designator().to_string()),
                        _ => None,
                    })
                    .collect()
            })
            .collect()
    }

    #[track_caller]
    fn check(offered: &[String], expected: &[&str], unexpected: &[&str]) {
        for name in expected {
            assert!(offered.iter().any(|other| other == name), "No {name}");
        }
        for name in unexpected {
            assert!(!offered.iter().any(|other| other == name), "Has {name}");
        }
    }

    #[test]
    fn declarations_of_processes_and_blocks() {
        let offered = complete_at(
            "\
entity ent is
end entity;

architecture rtl of ent is
  signal sig : bit;
begin
  sig <= '0';

  first : process
    variable first_var : bit;
    constant first_const : bit := '1';
  begin
    sig <= first_var;
    wait;
  end process;

  process
    variable second_var : bit;

    procedure proc is
      variable proc_var : bit;
    begin
      sig <= second_var;
    end procedure;
  begin
    sig <= second_var;
    wait;
  end process;

  blk : block
    signal blk_sig : bit;
  begin
    sig <= blk_sig;

    process
      variable inner_var : bit;
    begin
      sig <= inner_var;
      wait;
    end process;
  end block;
end architecture;
",
            "sig <= ",
        );
        let [architecture, first, procedure, second, block, inner] = &offered[..] else {
            panic!("Expected six places");
        };
        check(
            architecture,
            &["sig"],
            &["first_var", "second_var", "blk_sig", "inner_var"],
        );
        check(
            first,
            &["sig", "first_var", "first_const"],
            &["second_var", "blk_sig"],
        );
        check(
            procedure,
            &["sig", "second_var", "proc_var", "proc"],
            &["first_var"],
        );
        check(second, &["sig", "second_var", "proc"], &["proc_var"]);
        check(block, &["sig", "blk_sig"], &["inner_var", "first_var"]);
        check(inner, &["sig", "blk_sig", "inner_var"], &["second_var"]);
    }

    #[test]
    fn declarations_of_generate_bodies() {
        let offered = complete_at(
            "\
entity ent is
end entity;

architecture rtl of ent is
  signal sig : bit;
begin
  gen_for : for idx in 0 to 1 generate
    signal for_sig : bit;
  begin
    sig <= for_sig;
  end generate;

  gen_if : if true generate
    signal if_sig : bit;
  begin
    sig <= if_sig;
  elsif false generate
    sig <= '0';
  else generate
    signal else_sig : bit;
  begin
    sig <= else_sig;
  end generate;

  gen_case : case 1 generate
    when 0 =>
      signal zero_sig : bit;
    begin
      sig <= zero_sig;
    when others =>
      signal others_sig : bit;
    begin
      sig <= others_sig;
  end generate;
end architecture;
",
            "sig <= ",
        );
        let [gen_for, gen_if, gen_elsif, gen_else, zero, others] = &offered[..] else {
            panic!("Expected six places");
        };
        check(gen_for, &["sig", "for_sig", "idx"], &["if_sig"]);
        check(gen_if, &["sig", "if_sig"], &["for_sig", "idx", "else_sig"]);
        check(gen_elsif, &["sig"], &["if_sig", "else_sig"]);
        check(gen_else, &["sig", "else_sig"], &["if_sig"]);
        check(zero, &["sig", "zero_sig"], &["others_sig", "else_sig"]);
        check(others, &["sig", "others_sig"], &["zero_sig"]);
    }
}
