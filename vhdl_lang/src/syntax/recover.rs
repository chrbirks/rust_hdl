// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2024, Olof Kraigher olof.kraigher@gmail.com
/// Module for robust parsing
use crate::data::{Diagnostic, Symbol};
use crate::syntax::declarative_part::is_declarative_part;
use crate::syntax::parser::ParsingContext;
use crate::syntax::Kind::*;
use crate::syntax::{kind_str, kinds_error, kinds_str, Kind};
use crate::TokenId;

/// Skips tokens until one fulfils `cond`, a design unit starts or the file ends.
pub fn skip_until(ctx: &mut ParsingContext<'_>, cond: impl Fn(Kind) -> bool) {
    while let Some(kind) = ctx.stream.peek_kind() {
        if cond(kind) || at_design_unit(ctx) {
            break;
        }
        ctx.stream.skip();
    }
}

/// Parses what is inside of a construct that ends with `end <keyword>`.
pub fn in_block<T>(
    ctx: &mut ParsingContext<'_>,
    keyword: Kind,
    parse: impl FnOnce(&mut ParsingContext<'_>) -> T,
) -> T {
    ctx.blocks.push(keyword);
    let result = parse(ctx);
    ctx.blocks.pop();
    result
}

/// The keyword after the `end` at the current token, when it tells what ends.
fn end_keyword(ctx: &ParsingContext<'_>) -> Option<Kind> {
    match ctx.stream.nth_kind(1)? {
        Postponed => Some(Process),
        kind @ (If | Case | Loop | Process | Block | Generate | Record | Component | Protected
        | Units | Function | Procedure | Architecture | Entity | Package
        | Configuration | Context | View | For) => Some(kind),
        _ => None,
    }
}

/// Whether the `end` without a keyword at the current token ends one of the
/// constructs that are being parsed. It does when what follows `end [name];`
/// can follow such a construct. Otherwise it is an `end` whose keyword is
/// missing, as while `end if;` is typed.
fn ends_enclosing(ctx: &mut ParsingContext<'_>) -> bool {
    let state = ctx.stream.state();
    ctx.stream.skip();
    if ctx.stream.pop_optional_ident().is_none() {
        ctx.stream.pop_if_kind(StringLiteral);
    }
    let mut ends = false;
    if ctx.stream.skip_if_kind(SemiColon) {
        let after = ctx.stream.peek_kind();
        let after_end = (after == Some(End)).then(|| end_keyword(ctx)).flatten();
        let in_unit = matches!(after, None | Some(Use | Context)) || at_design_unit(ctx);
        let in_declarative_part = is_declarative_part(ctx) || after == Some(End);
        ends = ctx.blocks.iter().any(|block| match block {
            Function | Procedure => in_declarative_part && after_end != Some(*block),
            Architecture | Entity | Configuration | Context => in_unit,
            // Also declared in a declarative part
            Package => in_unit || in_declarative_part,
            _ => false,
        });
    }
    ctx.stream.set_state(state);
    ends
}

/// Expects the `end` of a construct that ends with `end <keyword>` and consumes it.
/// The keyword is checked but left for the caller.
///
/// An `end` of an enclosing construct is reported and left alone. An `end` without
/// its keyword is reported and skipped. The caller is then closed where it stands.
pub fn expect_end(ctx: &mut ParsingContext<'_>, keyword: Kind) -> Option<TokenId> {
    expect_end_of(ctx, keyword, true)
}

/// Like [expect_end], for a construct that may leave out the keyword after `end`.
pub fn expect_end_or_keyword(ctx: &mut ParsingContext<'_>, keyword: Kind) -> Option<TokenId> {
    expect_end_of(ctx, keyword, false)
}

fn expect_end_of(ctx: &mut ParsingContext<'_>, keyword: Kind, required: bool) -> Option<TokenId> {
    // Constructs that end at the same place report it once
    let report = ctx.missing_end.replace(ctx.stream.state()) != Some(ctx.stream.state());
    if !ctx.stream.next_kind_is(End) {
        if let Err(err) = ctx.stream.expect_kind(End) {
            if report {
                ctx.diagnostics.push(err);
            }
        }
        return None;
    }
    let is_own = match end_keyword(ctx) {
        Some(found) => found == keyword,
        None => !required,
    };
    if !is_own {
        let is_enclosing = end_keyword(ctx).is_some() || ends_enclosing(ctx);
        ctx.stream.skip();
        if let Err(err) = ctx.stream.expect_kind(keyword) {
            if report || !is_enclosing {
                ctx.diagnostics.push(err);
            }
        }
        if is_enclosing {
            ctx.stream.back();
        } else {
            // `end [label];` without the keyword
            if ctx.stream.next_kinds_are(&[Identifier, SemiColon]) {
                ctx.stream.skip();
            }
            ctx.stream.pop_if_kind(SemiColon);
            ctx.missing_end = None;
        }
        return None;
    }
    ctx.missing_end = None;
    let end_token = ctx.stream.get_current_token_id();
    ctx.stream.skip();
    Some(end_token)
}

/// Reports the error of a part that a construct can do without.
pub fn or_report<T: std::default::Default>(
    ctx: &mut ParsingContext<'_>,
    result: Result<T, Diagnostic>,
) -> T {
    result.unwrap_or_else(|err| {
        ctx.diagnostics.push(err);
        T::default()
    })
}

/// Expects `begin`. When it is missing, reports that and returns the last token.
pub fn expect_begin(ctx: &mut ParsingContext<'_>) -> TokenId {
    match ctx.stream.expect_kind(Begin) {
        Ok(begin_token) => begin_token,
        Err(err) => {
            ctx.diagnostics.push(err);
            ctx.stream.get_last_token_id()
        }
    }
}

/// Skips `end [keyword] [name] [;]` at the current token.
pub fn skip_end(ctx: &mut ParsingContext<'_>) {
    let has_keyword = end_keyword(ctx).is_some();
    ctx.stream.skip();
    if ctx.stream.skip_if_kind(Postponed) {
        ctx.stream.pop_if_kind(Process);
    } else if has_keyword {
        ctx.stream.skip();
    }
    ctx.stream.pop_if_kind(Body);
    ctx.stream.pop_if_kind(Que);
    if ctx.stream.pop_optional_ident().is_none() {
        ctx.stream.pop_if_kind(StringLiteral);
    }
    ctx.stream.pop_if_kind(SemiColon);
}

/// Skips the `end` at the current token when it ends none of the constructs
/// that are being parsed, such as a second `end if;`. Returns whether it did.
///
/// It is not reported when it is what is left of something that did not parse.
pub fn skip_stray_end(ctx: &mut ParsingContext<'_>, report: bool) -> bool {
    let Some(keyword) = end_keyword(ctx) else {
        return false;
    };
    if ctx.blocks.contains(&keyword) {
        return false;
    }
    if let Some(token) = ctx.stream.peek().filter(|_| report) {
        let keyword = kind_str(keyword);
        ctx.diagnostics.push(Diagnostic::syntax_error(
            token,
            format!("'end {keyword}' without a matching '{keyword}'"),
        ));
    }
    skip_end(ctx);
    true
}

/// The name of the subprogram whose declaration starts at the current token.
pub fn subprogram_name(ctx: &ParsingContext<'_>) -> Option<Symbol> {
    let stream = ctx.stream;
    let state = stream.state();
    if !stream.skip_if_kind(Pure) {
        stream.skip_if_kind(Impure);
    }
    stream.skip();
    let name = stream.pop_optional_ident();
    stream.set_state(state);
    name.map(|name| name.item)
}

/// Skips the statements of a subprogram whose head did not parse, from the
/// `begin` at the current token to its `end`.
///
/// Skips nothing and returns false when the `begin` belongs to the construct
/// around the subprogram, which is the case when the subprogram has no body.
pub fn skip_subprogram_statements(ctx: &mut ParsingContext<'_>, name: Option<&Symbol>) -> bool {
    let state = ctx.stream.state();
    ctx.stream.skip();
    loop {
        skip_until(ctx, |kind| kind == End);
        if !ctx.stream.next_kind_is(End) {
            break;
        }
        let is_own = match end_keyword(ctx) {
            Some(If | Case | Loop) => {
                skip_end(ctx);
                continue;
            }
            Some(Function | Procedure) => true,
            Some(_) => false,
            // `end;` or `end name;`, which may also end the construct around
            None => {
                let named = ctx.stream.nth_kind_is(1, Identifier);
                let end_state = ctx.stream.state();
                ctx.stream.skip();
                let end_name = ctx.stream.pop_optional_ident().map(|name| name.item);
                ctx.stream.set_state(end_state);
                let around_has_begin = matches!(
                    ctx.blocks.last(),
                    Some(Architecture | Entity | Function | Procedure)
                );
                (named && end_name.as_ref() == name) || !around_has_begin
            }
        };
        if is_own {
            skip_end(ctx);
            return true;
        }
        break;
    }
    ctx.stream.set_state(state);
    false
}

/// Reports and skips a token that has no meaning where it stands.
pub fn skip_unexpected(ctx: &mut ParsingContext<'_>) {
    if let Some(token) = ctx.stream.peek() {
        ctx.diagnostics.push(Diagnostic::syntax_error(
            token,
            format!("Unexpected {}", kinds_str(&[token.kind])),
        ));
        ctx.stream.skip();
    }
}

/// Whether a design unit starts at the current token.
/// It ends the design unit before it, even when that has no `end` yet.
pub fn at_design_unit(ctx: &ParsingContext<'_>) -> bool {
    let stream = ctx.stream;
    match stream.peek_kind() {
        Some(Library | Architecture) => true,
        Some(Entity) => stream.next_kinds_are(&[Entity, Identifier, Is]),
        Some(Configuration) => stream.next_kinds_are(&[Configuration, Identifier, Of]),
        Some(Context) => stream.next_kinds_are(&[Context, Identifier, Is]),
        Some(Package) => {
            stream.next_kinds_are(&[Package, Body])
                || (stream.next_kinds_are(&[Package, Identifier, Is])
                    && !stream.nth_kind_is(3, New))
        }
        _ => false,
    }
}

/// Special handling when expecting a semicolon.
/// When the next token is
/// * a semicolon, then consume that token and produce no error
/// * a token that could be confused with a semicolon (i.e., a comma),
///   then consume that token and report an error
/// * none of these choices: do not consume the token and report an error
pub fn expect_semicolon(ctx: &mut ParsingContext<'_>) -> Option<TokenId> {
    let token = match ctx.stream.peek_expect() {
        Ok(token) => token,
        Err(err) => {
            ctx.diagnostics
                .push(err.when(format!("expecting {}", kinds_str(&[SemiColon]))));
            return None;
        }
    };
    match token.kind {
        SemiColon => {
            ctx.stream.skip();
            Some(ctx.stream.get_last_token_id())
        }
        Colon => {
            ctx.stream.skip();
            ctx.diagnostics
                .push(kinds_error(token.pos.clone(), &[SemiColon]));
            Some(ctx.stream.get_last_token_id())
        }
        _ => {
            ctx.diagnostics
                .push(kinds_error(ctx.stream.pos_before(token), &[SemiColon]));
            None
        }
    }
}

/// Expect the next token to be a SemiColon, or return the last token.
/// The behavior is the same as [expect_semicolon].
#[must_use]
pub fn expect_semicolon_or_last(ctx: &mut ParsingContext<'_>) -> TokenId {
    expect_semicolon(ctx).unwrap_or_else(|| ctx.stream.get_last_token_id())
}

#[cfg(test)]
mod tests {
    use crate::analysis::tests::Code;
    use crate::ast::token_range::WithTokenSpan;
    use crate::ast::{
        AnyDesignUnit, AnyPrimaryUnit, AnySecondaryUnit, ArchitectureBody, ConcurrentStatement,
        Declaration, DesignFile, LabeledConcurrentStatement, ProcessStatement, SensitivityList,
    };
    use crate::syntax::declarative_part::parse_declarative_part;
    use crate::syntax::test::check_diagnostics;
    use crate::syntax::VHDLParser;
    use crate::VHDLStandard;
    use assert_matches::assert_matches;
    use vhdl_lang::ast::{ObjectClass, ObjectDeclaration};
    use vhdl_lang::Diagnostic;

    #[test]
    fn recover_from_semicolon_in_declarative_path() {
        let code = Code::new(
            "\
signal x : std_logic := a.
signal y: bit;
",
        );
        let (declarations, diagnostics) = code.parse_ok(|ctx| Ok(parse_declarative_part(ctx)));
        assert_eq!(
            declarations,
            vec![
                WithTokenSpan::new(
                    Declaration::Object(ObjectDeclaration {
                        class: ObjectClass::Signal,
                        idents: vec![code.s1("x").decl_ident()],
                        colon_token: code.s1(":").token(),
                        subtype_indication: code.s1("std_logic").subtype_indication(),
                        expression: Some(code.s1("a.").s1("a").cond_expr())
                    }),
                    code.s1("signal x : std_logic := a.").token_span()
                ),
                WithTokenSpan::new(
                    Declaration::Object(ObjectDeclaration {
                        class: ObjectClass::Signal,
                        idents: vec![code.s1("y").decl_ident()],
                        colon_token: code.s(":", 3).token(),
                        subtype_indication: code.s1("bit").subtype_indication(),
                        expression: None
                    }),
                    code.s1("signal y: bit;").token_span()
                ),
            ]
        );
        check_diagnostics(
            diagnostics,
            vec![
                Diagnostic::syntax_error(
                    code.s1(".").pos().pos_at_end(),
                    "Expected '{identifier}', '{character}', '{string}' or 'all'",
                ),
                Diagnostic::syntax_error(code.s1(".").pos().pos_at_end(), "Expected ';'"),
            ],
        );
    }

    fn parse(text: &str) -> (Code, DesignFile, Vec<Diagnostic>) {
        let code = Code::new(text);
        let mut diagnostics = Vec::new();
        let file = VHDLParser::new(VHDLStandard::VHDL2008)
            .parse_design_source(code.source(), &mut diagnostics);
        (code, file, diagnostics)
    }

    fn architecture_of(file: &DesignFile) -> &ArchitectureBody {
        file.design_units
            .iter()
            .find_map(|(_, unit)| match unit {
                AnyDesignUnit::Secondary(AnySecondaryUnit::Architecture(body)) => Some(body),
                _ => None,
            })
            .expect("architecture")
    }

    fn process(statement: &LabeledConcurrentStatement) -> &ProcessStatement {
        match &statement.statement.item {
            ConcurrentStatement::Process(process) => process,
            other => panic!("Expected a process, got {other:?}"),
        }
    }

    /// An architecture of the entity `e` with the signal `x`
    fn in_architecture(declarations: &str, statements: &str) -> String {
        format!(
            "\
entity e is
end entity;

architecture a of e is
  signal x : bit;
{declarations}begin
{statements}end architecture;
"
        )
    }

    /// A process followed by an assignment
    fn in_process(statements: &str) -> String {
        in_architecture(
            "",
            &format!(
                "\
  process
  begin
{statements}  end process;
  x <= '1';
"
            ),
        )
    }

    #[test]
    fn sequential_statement_without_end_is_closed_by_the_end_around_it() {
        for (head, keyword) in [
            ("if x = '1' then", "if"),
            ("case x is when '1' =>", "case"),
            ("for i in 0 to 1 loop", "loop"),
            ("while x = '1' loop", "loop"),
        ] {
            let (code, file, diagnostics) =
                parse(&in_process(&format!("    {head}\n      x <= '0';\n")));
            let architecture = architecture_of(&file);
            assert_eq!(architecture.statements.len(), 2, "{head}");
            assert_eq!(process(&architecture.statements[0]).statements.len(), 1);
            check_diagnostics(
                diagnostics,
                vec![Diagnostic::syntax_error(
                    code.s("process", 2),
                    format!("Expected '{keyword}'"),
                )],
            );
        }
    }

    #[test]
    fn concurrent_statement_without_end_is_closed_by_the_end_around_it() {
        for (head, keyword) in [
            ("p : process begin", "process"),
            ("b : block begin", "block"),
            ("g : if true generate", "generate"),
            ("g : for i in 0 to 1 generate", "generate"),
            ("g : case 1 generate when 1 =>", "generate"),
        ] {
            let (code, file, diagnostics) =
                parse(&in_architecture("", &format!("  {head}\n    x <= '0';\n")));
            assert_eq!(file.design_units.len(), 2, "{head}");
            assert_eq!(architecture_of(&file).statements.len(), 1, "{head}");
            check_diagnostics(
                diagnostics,
                vec![Diagnostic::syntax_error(
                    code.s("architecture", 2),
                    format!("Expected '{keyword}'"),
                )],
            );
        }
    }

    #[test]
    fn end_without_its_keyword_ends_the_innermost_statement() {
        for end in ["end;", "end", "end main;"] {
            let (code, file, diagnostics) = parse(&in_architecture(
                "",
                &format!(
                    "\
  main : process
  begin
    for i in 0 to 1 loop
      if x = '1' then
        x <= '0';
      {end}
      x <= '1';
    end loop;
    wait;
  end process;
  x <= '1';
"
                ),
            ));
            let architecture = architecture_of(&file);
            assert_eq!(architecture.statements.len(), 2, "{end}");
            assert_eq!(process(&architecture.statements[0]).statements.len(), 2);
            let after_end = match end {
                "end;" => code.s1("end;").s1(";").pos(),
                // The next token is on another line
                "end" => code.s("end", 2).pos().pos_at_end(),
                _ => code.s("main", 2).pos(),
            };
            check_diagnostics(
                diagnostics,
                vec![Diagnostic::syntax_error(after_end, "Expected 'if'")],
            );
        }

        // While `end process;` is typed
        let (code, file, diagnostics) = parse(&in_architecture(
            "",
            "\
  process
  begin
    wait;
  end
  x <= '1';
",
        ));
        assert_eq!(architecture_of(&file).statements.len(), 2);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s("end", 2).pos().pos_at_end(),
                "Expected 'process'",
            )],
        );
    }

    #[test]
    fn end_without_a_keyword_ends_what_can_end_there() {
        // A design unit follows
        let (code, file, diagnostics) = parse(
            "\
entity e is
end entity;

architecture a of e is
begin
  process
  begin
    if x then
      x <= '0';
end;

entity e2 is
end entity;
",
        );
        assert_eq!(file.design_units.len(), 3);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("end;").s1(";"),
                "Expected 'if'",
            )],
        );

        // A declaration follows
        let (code, file, diagnostics) = parse(&in_architecture(
            "\
  function f(a : bit) return bit is
  begin
    if a = '1' then
      return '0';
  end;
  signal s : bit;
",
            "  x <= '1';\n",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.decl.len(), 3);
        assert_eq!(architecture.statements.len(), 1);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("end;").s1(";"),
                "Expected 'if'",
            )],
        );
    }

    #[test]
    fn nested_statements_without_end_are_reported_once() {
        let (code, file, diagnostics) = parse(&in_process(
            "\
    for i in 0 to 1 loop
      if x = '1' then
        x <= '0';
",
        ));
        assert_eq!(architecture_of(&file).statements.len(), 2);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s("process", 2),
                "Expected 'if'",
            )],
        );
    }

    #[test]
    fn statement_with_a_broken_head_keeps_what_it_contains() {
        let (code, file, diagnostics) = parse(&in_process(
            "\
    if x = then
      x <= '0';
    elsif x then
      x <= '1';
    else
      x <= '0';
    end if;
    x <= '1';
",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.statements.len(), 2);
        assert_eq!(process(&architecture.statements[0]).statements.len(), 4);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("then"),
                "Expected {expression}",
            )],
        );

        let (code, file, diagnostics) = parse(&in_process(
            "\
    case x is
      when =>
        x <= '0';
      when others =>
        x <= '1';
    end case;
    x <= '1';
",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.statements.len(), 2);
        assert_eq!(process(&architecture.statements[0]).statements.len(), 3);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("=>"),
                "Expected {expression}",
            )],
        );

        let (code, file, diagnostics) = parse(&in_architecture(
            "",
            "\
  g : if generate
    x <= '0';
  end generate;
  x <= '1';
",
        ));
        assert_eq!(architecture_of(&file).statements.len(), 2);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("generate"),
                "Expected {expression}",
            )],
        );
    }

    #[test]
    fn end_without_a_statement_is_skipped() {
        let (code, file, diagnostics) = parse(&in_process(
            "\
    x <= '0';
    end if;
    x <= '1';
",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.statements.len(), 2);
        assert_eq!(process(&architecture.statements[0]).statements.len(), 2);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("end if").s1("end"),
                "'end if' without a matching 'if'",
            )],
        );
    }

    #[test]
    fn broken_sensitivity_list_keeps_the_process() {
        let (code, file, diagnostics) = parse(&in_architecture(
            "",
            "\
  process (x, )
  begin
    x <= '0';
  end process;
",
        ));
        let architecture = architecture_of(&file);
        let process = process(&architecture.statements[0]);
        assert_eq!(process.statements.len(), 1);
        assert_matches!(
            process.sensitivity_list.as_ref().map(|list| &list.item),
            Some(SensitivityList::Names(names)) if names.len() == 1
        );
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1(", )").s1(")"),
                "Expected '{identifier}', '{character}', '{string}' or 'all'",
            )],
        );
    }

    #[test]
    fn design_unit_with_a_broken_body_is_kept() {
        // No `begin`
        let (code, file, diagnostics) = parse(
            "\
entity e is
end entity;

architecture a of e is
  signal x : bit;
  x <= '1';
end architecture;
",
        );
        assert_eq!(file.design_units.len(), 2);
        assert_eq!(architecture_of(&file).decl.len(), 1);
        assert_eq!(diagnostics.len(), 2);
        assert_eq!(
            diagnostics[1],
            Diagnostic::syntax_error(code.s1("'1';").pos().pos_at_end(), "Expected 'begin'")
        );

        // No `is`
        let (code, file, diagnostics) = parse(
            "\
entity e
end entity;

architecture a of e
  signal x : bit;
begin
end architecture;
",
        );
        assert_eq!(file.design_units.len(), 2);
        assert_eq!(architecture_of(&file).decl.len(), 1);
        check_diagnostics(
            diagnostics,
            vec![
                Diagnostic::syntax_error(code.s1("entity e").pos().pos_at_end(), "Expected 'is'"),
                Diagnostic::syntax_error(code.s1("a of e").pos().pos_at_end(), "Expected 'is'"),
            ],
        );

        // No `end`
        let (_, file, diagnostics) = parse(
            "\
entity e is
end entity;

architecture a of e is
  signal x : bit;
begin
  process
  begin
    if x = '1' then
      x <= '0';",
        );
        assert_eq!(file.design_units.len(), 2);
        let architecture = architecture_of(&file);
        assert_eq!(process(&architecture.statements[0]).statements.len(), 1);
        assert_eq!(diagnostics.len(), 1);
        assert_eq!(
            diagnostics[0].message,
            "Unexpected EOF, when expecting 'end'"
        );
    }

    #[test]
    fn next_design_unit_ends_the_one_before() {
        let (code, file, diagnostics) = parse(
            "\
entity e is
end entity;

architecture a of e is
begin
  process
  begin
    if x then
entity e2 is
end entity;
",
        );
        assert_eq!(file.design_units.len(), 3);
        assert_matches!(
            file.design_units[2].1,
            AnyDesignUnit::Primary(AnyPrimaryUnit::Entity(_))
        );
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("then").pos().pos_at_end(),
                "Expected 'end'",
            )],
        );
    }

    #[test]
    fn text_between_design_units_is_skipped() {
        let (code, file, diagnostics) = parse(
            "\
entity e is
end entity;

psl property p;
end psl;

entity e2 is
end entity;
",
        );
        assert_eq!(file.design_units.len(), 2);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("psl"),
                "Expected 'library', 'use', 'context', 'entity', 'architecture', \
                 'configuration' or 'package'",
            )],
        );
    }

    #[test]
    fn broken_declaration_keeps_the_declarations_after_it() {
        let (_, file, diagnostics) = parse(&in_architecture(
            "\
  type t is record
    a : ;
  end record;
  signal s : bit;
",
            "",
        ));
        assert_eq!(architecture_of(&file).decl.len(), 2);
        assert_eq!(diagnostics.len(), 1);

        // The statements of the function are skipped, its variable is kept
        let (_, file, diagnostics) = parse(&in_architecture(
            "\
  function f(a : ) return bit is
    variable v : bit;
  begin
    if v = '1' then
      return '1';
    end if;
    return '0';
  end function;
  signal s : bit;
",
            "  x <= '1';\n",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.decl.len(), 3);
        assert_eq!(architecture.statements.len(), 1);
        assert_eq!(diagnostics.len(), 1);

        // The head of a function without a body
        let (_, file, diagnostics) = parse(&in_architecture(
            "\
  function f(a : bit) return
  signal s : bit;
",
            "  x <= '1';\n",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.decl.len(), 2);
        assert_eq!(architecture.statements.len(), 1);
        assert_eq!(diagnostics.len(), 1);
    }

    #[test]
    fn subprogram_body_without_end_is_closed_by_the_begin_around_it() {
        let (code, file, diagnostics) = parse(&in_architecture(
            "\
  function f(a : bit) return bit is
  begin
    return a;
",
            "  x <= '1';\n",
        ));
        let architecture = architecture_of(&file);
        assert_eq!(architecture.decl.len(), 2);
        assert_eq!(architecture.statements.len(), 1);
        check_diagnostics(
            diagnostics,
            vec![Diagnostic::syntax_error(
                code.s1("return a;").pos().pos_at_end(),
                "Expected 'end'",
            )],
        );
    }

    #[test]
    fn interface_list_without_closing_parenthesis() {
        let (code, file, diagnostics) = parse(
            "\
entity e is
  port (
    a : in bit;
    b : in bit
end entity;

architecture a of e is
begin
end architecture;
",
        );
        assert_eq!(file.design_units.len(), 2);
        let AnyDesignUnit::Primary(AnyPrimaryUnit::Entity(entity)) = &file.design_units[0].1 else {
            panic!("Expected an entity");
        };
        assert_eq!(entity.port_clause.as_ref().unwrap().items.len(), 2);
        let line_end = code.s1("b : in bit").pos().pos_at_end();
        check_diagnostics(
            diagnostics,
            vec![
                Diagnostic::syntax_error(&line_end, "Expected ';' or ')'"),
                Diagnostic::syntax_error(&line_end, "Expected ';'"),
            ],
        );
    }

    #[test]
    fn string_without_end_quote_ends_with_its_line() {
        let (_, file, diagnostics) = parse(&in_architecture(
            "",
            "  assert false report \"abc;\n  x <= '1';\n",
        ));
        assert_eq!(file.design_units.len(), 2);
        assert_eq!(diagnostics[0].message, "Multi line string");
    }

    const DESIGN: &str = "\
library ieee;
use ieee.std_logic_1164.all;

package pkg is
  type rec_t is record
    a : std_logic;
    b : std_logic;
  end record;
  constant c : natural := 1;
  function f(x : std_logic; y : natural) return std_logic;
  component comp is
    port (clk : in std_logic);
  end component;
end package;

package body pkg is
  function f(x : std_logic; y : natural) return std_logic is
    variable v : std_logic;
  begin
    if y = 0 then
      v := x;
    else
      v := not x;
    end if;
    return v;
  end function;
end package body;

library ieee;
use ieee.std_logic_1164.all;
use work.pkg.all;

entity top is
  generic (width : natural := 8);
  port (
    clk : in std_logic;
    q : out std_logic_vector(width - 1 downto 0)
  );
end entity top;

architecture rtl of top is
  signal rst : std_logic;
  signal rec : rec_t;
  type state_t is (idle, run);
  signal state : state_t;
begin
  u : comp port map (clk => clk);

  gen : for i in 0 to width - 1 generate
    q(i) <= rst when state = idle else rec.a;
  end generate;

  main : process (clk)
    variable n : natural;
  begin
    if rising_edge(clk) then
      case state is
        when idle =>
          state <= run;
        when others =>
          for i in 0 to 3 loop
            n := n + i;
          end loop;
      end case;
    end if;
  end process main;
end architecture rtl;
";

    /// The heads of the design units of [DESIGN]
    const HEADS: [&str; 4] = [
        "package pkg is",
        "package body pkg is",
        "entity top is",
        "architecture rtl of top is",
    ];

    /// The start and end of every token of [DESIGN], as offsets into its text
    fn token_offsets() -> Vec<(usize, usize)> {
        let line_starts: Vec<usize> = std::iter::once(0)
            .chain(DESIGN.match_indices('\n').map(|(idx, _)| idx + 1))
            .collect();
        let offset = |pos: crate::Position| line_starts[pos.line as usize] + pos.character as usize;
        Code::new(DESIGN)
            .tokenize()
            .iter()
            .map(|token| (offset(token.pos.start()), offset(token.pos.end())))
            .collect()
    }

    #[test]
    fn file_that_ends_anywhere_keeps_the_design_units_it_started() {
        assert_eq!(parse(DESIGN).1.design_units.len(), HEADS.len());
        for (_, end) in token_offsets() {
            let text = &DESIGN[..end];
            let started = HEADS
                .iter()
                .filter(|head| DESIGN.find(*head).unwrap() + head.len() <= end)
                .count();
            let (_, file, _) = parse(text);
            let found = file.design_units.len();
            assert!(
                found == started || found == started + 1,
                "Found {found} design units, {started} have started in:\n{text}"
            );
        }
    }

    #[test]
    fn file_without_one_token_keeps_the_other_design_units() {
        for (start, end) in token_offsets() {
            let text = format!("{}{}", &DESIGN[..start], &DESIGN[end..]);
            let in_head = HEADS.iter().any(|head| {
                let head_start = DESIGN.find(head).unwrap();
                head_start <= start && end <= head_start + head.len()
            });
            let (_, file, _) = parse(&text);
            let found = file.design_units.len();
            assert!(
                found == HEADS.len() || (in_head && found == HEADS.len() - 1),
                "Found {found} design units without `{}` in:\n{text}",
                &DESIGN[start..end]
            );
        }
    }
}
