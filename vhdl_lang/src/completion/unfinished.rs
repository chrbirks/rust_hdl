// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

//! Completion in code that is being written, and is therefore not correct.

use crate::analysis::tests::{Code, LibraryBuilder};
use crate::syntax::Kind;
use crate::{list_completion_options, CompletionItem, Position};

const PKG: &str = "\
package pkg is
  constant const : natural := 1;
  type rec_t is record
    field : bit;
  end record;
  function func(arg : bit) return bit;
end package;
";

const ENT: &str = "\
entity ent is
  port (clk : in bit);
end entity;

entity sub is
  generic (width : natural);
  port (
    sub_clk : in bit;
    sub_rst : in bit
  );
end entity;
";

/// An architecture of `ent` that uses [PKG], with the signal `sig`
fn in_architecture(statements: &str) -> String {
    format!(
        "\
use work.pkg.all;

architecture rtl of ent is
  signal sig : bit;
begin
{statements}
end architecture;
"
    )
}

/// The names that are offered at the `|` in `text`, in lower case.
/// It is a file of the library `lib`, which also has [PKG] and [ENT].
fn complete(text: &str) -> Vec<String> {
    let (before, after) = text.split_once('|').expect("No cursor");
    let line = before.matches('\n').count();
    let character = before.rsplit('\n').next().unwrap().chars().count();
    let cursor = Position::new(line as u32, character as u32);

    let mut builder = LibraryBuilder::new();
    builder.code("lib", PKG);
    builder.code("lib", ENT);
    let code = builder.code("lib", &format!("{before}{after}"));
    let (root, _) = builder.get_analyzed_root();
    let library = root.symbol_utf8("lib");
    list_completion_options(&root, code.source(), cursor, Some(&library))
        .into_iter()
        .filter_map(|item| match item {
            CompletionItem::Simple(ent)
            | CompletionItem::Formal(ent)
            | CompletionItem::Instantiation(ent, _) => Some(ent.designator().to_string()),
            CompletionItem::Overloaded(designator, _) => Some(designator.to_string()),
            CompletionItem::Work => Some("work".to_owned()),
            CompletionItem::Attribute(attribute) => Some(attribute.to_string()),
            CompletionItem::Keyword(_) => None,
        })
        .map(|name| name.to_lowercase())
        .collect()
}

/// The names that are not offered at the `|` in `text`.
fn not_offered<'a>(text: &str, names: &[&'a str]) -> Vec<&'a str> {
    let offered = complete(text);
    names
        .iter()
        .filter(|name| !offered.iter().any(|other| other == *name))
        .copied()
        .collect()
}

#[track_caller]
fn assert_offers(text: &str, names: &[&str]) {
    let missing = not_offered(text, names);
    assert!(missing.is_empty(), "{missing:?} is not offered in:\n{text}");
}

#[track_caller]
fn assert_offers_not(text: &str, names: &[&str]) {
    let offered = complete(text);
    for name in names {
        assert!(
            !offered.iter().any(|other| other == name),
            "`{name}` is offered in:\n{text}"
        );
    }
}

#[test]
fn after_the_end_of_a_design_unit() {
    let text = "\
package other is
  constant other_const : natural := 1;
end package;

use work.pkg.all;

architecture rtl of ent is
  signal sig : bit;
begin
  process
  begin
    wait;
end architecture;

  sig <= |
";
    assert_offers(text, &["sig", "clk", "const", "bit", "work"]);
    assert_offers_not(text, &["other_const"]);
}

#[test]
fn behind_what_is_not_finished() {
    // The cursor is behind the last token of the function, process and architecture
    let text = "\
use work.pkg.all;

architecture rtl of ent is
  signal sig : bit;

  function fun return bit is
    variable fun_var : bit;
  begin
    return
      |
";
    assert_offers(text, &["sig", "clk", "const", "fun_var"]);

    let text = "\
use work.pkg.all;

architecture rtl of ent is
  signal sig : bit;
begin
  process
    variable var : bit;
  begin
    if sig = '1' then
      var :=
        |

  other : process
    variable other_var : bit;
  begin
    wait;
  end process;
end architecture;
";
    assert_offers(text, &["sig", "clk", "const", "var"]);

    // The process before the cursor is finished
    let text = "\
architecture rtl of ent is
  signal sig : bit;
begin
  process
    variable var : bit;
  begin
    wait;
  end process;

  sig <=
    |
";
    assert_offers(text, &["sig", "clk"]);
    assert_offers_not(text, &["var"]);
}

#[test]
fn design_unit_without_its_primary_unit() {
    let architecture = "\
library lib;
use lib.pkg.all;

architecture rtl of missing is
  signal sig : bit;
begin
  sig <= |
end architecture;
";
    assert_offers(
        architecture,
        &["const", "func", "rec_t", "bit", "lib", "work"],
    );

    let package_body = "\
use work.pkg.const;

package body missing is
  constant c : natural := |
end package body;
";
    assert_offers(package_body, &["const", "natural"]);
    assert_offers_not(package_body, &["func"]);
}

#[test]
fn design_unit_that_is_a_duplicate() {
    let text = "\
architecture rtl of ent is
begin
end architecture;

architecture rtl of ent is
  signal sig : bit;
begin
  sig <= |
end architecture;
";
    assert_offers(text, &["clk", "bit"]);
}

#[test]
fn before_the_first_design_unit() {
    assert_offers("library lib;\nuse lib.|", &["pkg", "ent"]);
    assert_offers("use work.|", &["pkg", "ent"]);
    assert_offers("use work.pkg.|", &["const", "func"]);
    assert_offers("use work.pkg.co|", &["const", "func"]);
    assert_offers("use work.|\n\nentity e2 is\nend entity;\n", &["pkg", "ent"]);
}

#[test]
fn selected_name_in_a_design_unit_that_is_not_analysed() {
    let text = "\
use work.pkg.all;

architecture rtl of missing is
  signal sig : rec_t;
begin
  sig.field <= work.pkg.|
end architecture;
";
    assert_offers(text, &["const", "func"]);
}

#[test]
fn after_text_that_is_no_token() {
    let text = "\
use work.pkg.all;

architecture rtl of ent is
begin
  assert false report \"unfinished;
  clk <= work.pkg.|
end architecture;
";
    assert_offers(text, &["const", "func"]);
    assert_offers(&text.replace("work.pkg.|", "|"), &["clk", "const"]);
}

#[test]
fn attribute_of_a_name_in_a_statement_that_does_not_parse() {
    let text = "\
architecture rtl of ent is
  signal sig : bit;
begin
  process
  begin
    if sig'| then
  end process;
end architecture;
";
    assert_offers(text, &["event"]);
}

#[test]
fn in_parentheses() {
    for statement in [
        "  sig <= func(|);",
        "  sig <= func(|",
        "  sig <= func(si|",
        "  sig <= func(sig, |);",
        "  sig <= (|",
        "  sig <= (sig and |) or clk;",
        "  process begin\n    if (|) then\n    end if;\n  end process;",
        "  process begin\n    if (|\n  end process;",
        "  process begin\n    report func(|\n  end process;",
    ] {
        assert_offers(
            &in_architecture(statement),
            &["sig", "clk", "const", "func"],
        );
    }
}

#[test]
fn formals_of_a_map_aspect() {
    for (statement, formal) in [
        ("  u : entity work.sub port map (|);", "sub_clk"),
        (
            "  u : entity work.sub port map (sub_clk => clk, |);",
            "sub_rst",
        ),
        (
            "  u : entity work.sub generic map (|) port map (sub_clk => clk);",
            "width",
        ),
        // Without the end of the statement
        ("  u : entity work.sub port map (|", "sub_clk"),
        ("  u : entity work.sub port map (sub_|", "sub_clk"),
        (
            "  u : entity work.sub port map (sub_clk => clk, |",
            "sub_rst",
        ),
        ("  u : entity work.sub generic map (|", "width"),
        (
            "  u : entity work.sub generic map (width => 1) port map (|",
            "sub_rst",
        ),
        (
            "  u : entity work.sub port map (|\n  sig <= clk;",
            "sub_clk",
        ),
    ] {
        let text = in_architecture(statement);
        assert_offers(&text, &[formal]);
        assert_offers_not(&text, &["sig", "const"]);
    }

    // A formal that already is associated is not offered again
    let text = in_architecture("  u : entity work.sub port map (sub_clk => clk, |");
    assert_offers_not(&text, &["sub_clk"]);
}

#[test]
fn actuals_of_a_map_aspect() {
    for statement in [
        "  u : entity work.sub port map (sub_clk => |);",
        "  u : entity work.sub port map (sub_clk => |",
        "  u : entity work.sub port map (sub_clk => func(|",
        "  u : entity work.sub port map (sub_clk => func(|));",
        // Nothing is known about what is instantiated
        "  u : entity work.missing port map (|",
        // All formals are associated
        "  u : entity work.sub port map (sub_clk => clk, sub_rst => clk, |",
    ] {
        let text = in_architecture(statement);
        assert_offers(&text, &["sig", "clk", "const"]);
        assert_offers_not(&text, &["sub_clk"]);
    }
}

/// A design in the library of [PKG] and [ENT]. The comment marks a cursor.
const DESIGN: &str = "\
use work.pkg.all;

entity top is
  generic (top_width : natural := 8);
  port (
    top_clk : in bit;
    q : out bit_vector(top_width - 1 downto 0)
  );
end entity top;

architecture rtl of top is
  signal rst : bit;
  signal rec : rec_t;
  type state_t is (idle, run);
  signal state : state_t;

  function helper(arg : bit) return bit is
    variable helper_var : bit;
  begin
    helper_var := not arg;
    return helper_var;
  end function;
begin
  u : entity work.sub
    generic map (width => top_width)
    port map (sub_clk => top_clk, sub_rst => rst);

  gen : for i in 0 to top_width - 1 generate
    q(i) <= rst when state = idle else rec.field;
  end generate;

  main : process (top_clk)
    variable count : natural;
  begin
    if top_clk'event and top_clk = '1' then
      case state is
        when idle =>
          state <= run;
        when others =>
          for i in 0 to 3 loop
            count := count +
              -- cursor
              const;
          end loop;
      end case;
      rst <= func(rec.field);
    end if;
  end process main;
end architecture rtl;
";

/// The start and end of every token of [DESIGN], as offsets into its text, and its kind
fn design_tokens() -> Vec<(usize, usize, Kind)> {
    let line_starts: Vec<usize> = std::iter::once(0)
        .chain(DESIGN.match_indices('\n').map(|(idx, _)| idx + 1))
        .collect();
    let offset = |pos: Position| line_starts[pos.line as usize] + pos.character as usize;
    Code::new(DESIGN)
        .tokenize()
        .iter()
        .map(|token| {
            (
                offset(token.pos.start()),
                offset(token.pos.end()),
                token.kind,
            )
        })
        .collect()
}

/// The offset in [DESIGN] where `text` ends
fn end_of(text: &str) -> usize {
    DESIGN.find(text).expect(text) + text.len()
}

/// A name, the text that declares it and the text that ends its scope
const NAMES: [(&str, &str, Option<&str>); 12] = [
    ("bit", "", None),
    ("const", "use work.pkg.all;", None),
    ("top_width", "top_width : natural := 8);", None),
    ("top_clk", "top_clk : in bit;", None),
    ("q", "downto 0)\n  );", None),
    ("rst", "signal rst : bit;", None),
    ("rec", "signal rec : rec_t;", None),
    ("idle", "type state_t is (idle, run);", None),
    ("state", "signal state : state_t;", None),
    (
        "helper_var",
        "variable helper_var : bit;",
        Some("  end function;"),
    ),
    ("helper", "end function;", None),
    (
        "count",
        "variable count : natural;",
        Some("  end process main;"),
    ),
];

/// What must be offered when [DESIGN] ends after the token `last`
/// and a name is typed there.
fn names_after(tokens: &[(usize, usize, Kind)], last: usize) -> Vec<&'static str> {
    let (_, end, kind) = tokens[last];
    let before = &DESIGN[..end];
    match kind {
        Kind::SemiColon => vec![],
        Kind::Library | Kind::Use => vec!["work"],
        Kind::Tick => vec!["event"],
        Kind::Dot if before.ends_with("work.pkg.") => vec!["const", "func"],
        Kind::Dot if before.ends_with("work.") => vec!["pkg", "sub"],
        Kind::Dot => vec!["field"],
        Kind::LeftPar if before.ends_with("generic map (") => vec!["width"],
        Kind::LeftPar if before.ends_with("port map (") => vec!["sub_clk", "sub_rst"],
        Kind::Comma if before.ends_with("sub_clk => top_clk,") => vec!["sub_rst"],
        _ => NAMES
            .iter()
            .filter(|(_, declared, scope_end)| {
                end_of(declared) <= end
                    && scope_end.is_none_or(|scope_end| end <= DESIGN.find(scope_end).unwrap())
            })
            .map(|(name, _, _)| *name)
            .collect(),
    }
}

#[test]
fn file_that_ends_anywhere() {
    let tokens = design_tokens();
    let mut failures = Vec::new();
    for (idx, (_, end, kind)) in tokens.iter().enumerate() {
        let line = DESIGN[..*end].lines().last().unwrap();

        // A name is being typed
        let text = format!("{} x|", &DESIGN[..*end]);
        if *kind != Kind::SemiColon {
            let missing = not_offered(&text, &names_after(&tokens, idx));
            if !missing.is_empty() {
                failures.push(format!("{missing:?} after `{line} x`"));
            }
        }

        // Nothing is typed yet. A name before the cursor is the one being typed.
        let text = format!("{}\n|", &DESIGN[..*end]);
        let last = match kind {
            Kind::Identifier => idx.saturating_sub(1),
            _ => idx,
        };
        let missing = not_offered(&text, &names_after(&tokens, last));
        if !missing.is_empty() {
            failures.push(format!("{missing:?} on the line after `{line}`"));
        }
    }
    assert!(failures.is_empty(), "Not offered:\n{}", failures.join("\n"));
}

#[test]
fn file_without_one_token() {
    let cursor = "-- cursor";
    let cursor_at = DESIGN.find(cursor).unwrap();
    // The tokens whose absence leaves a name undeclared
    let needed = |name: &str, range: std::ops::Range<usize>| {
        let needs: &[&str] = match name {
            "const" => &["use work.pkg.all;"],
            // Without the entity, the architecture is not analysed
            "top_clk" => &[
                "entity top is",
                "generic (top_width : natural := 8);\n  port (\n    top_clk : in bit;",
            ],
            "rst" => &[
                "entity top is",
                "architecture rtl of top",
                "signal rst : bit;",
            ],
            "state" => &[
                "entity top is",
                "architecture rtl of top",
                "type state_t is (idle, run);\n  signal state : state_t;",
            ],
            "count" => &[
                "entity top is",
                "architecture rtl of top",
                "main : process (top_clk)\n    variable count : natural;",
            ],
            _ => unreachable!(),
        };
        needs.iter().any(|text| {
            let start = DESIGN.find(text).unwrap();
            start <= range.start && range.end <= start + text.len()
        })
    };
    let mut failures = Vec::new();
    for (start, end, _) in design_tokens() {
        let (before, after) = if end <= cursor_at {
            (
                format!("{}{}", &DESIGN[..start], &DESIGN[end..cursor_at]),
                DESIGN[cursor_at..].to_owned(),
            )
        } else {
            (
                DESIGN[..cursor_at].to_owned(),
                format!("{}{}", &DESIGN[cursor_at..start], &DESIGN[end..]),
            )
        };
        let names: Vec<_> = ["const", "top_clk", "rst", "state", "count"]
            .into_iter()
            .filter(|name| !needed(name, start..end))
            .collect();
        let missing = not_offered(&format!("{before}|{after}"), &names);
        if !missing.is_empty() {
            let line = DESIGN[..end].lines().last().unwrap();
            failures.push(format!("{missing:?} without the last token of `{line}`"));
        }
    }
    assert!(failures.is_empty(), "Not offered:\n{}", failures.join("\n"));
}

/// States of a file while it is edited, each with names that must be offered at its cursor.
fn states() -> Vec<(&'static str, String, Vec<&'static str>)> {
    const TOP: &str = "\
entity top is
  port (clk : in bit);
end entity;
";
    // An architecture of `ent`
    let a = |statements: &str| {
        format!(
            "\
use work.pkg.all;

architecture rtl of ent is
  type state_t is (idle, run);
  signal rst : bit;
  signal rec : rec_t;
  signal count : bit_vector(7 downto 0);
begin
{statements}
end architecture;
"
        )
    };
    // With a declaration at the end of the declarative part
    let d = |declaration: &str, statements: &str| {
        a(statements).replace("begin\n", &format!("{declaration}\nbegin\n"))
    };
    // With a process around the statements
    let p = |statements: &str| {
        a(&format!(
            "  process (clk)\n    variable var : bit;\n  begin\n{statements}\n  end process;"
        ))
    };
    // An architecture of an entity of the same file
    let t = |entity: &str, statements: &str| {
        format!(
            "{entity}\n{}",
            a(statements).replace("of ent is", "of top is")
        )
    };
    let names = vec!["rst", "count", "clk", "const", "func", "bit"];
    let in_process = vec!["var", "rst", "count", "clk", "const", "func"];
    let field = vec!["field"];
    let types = vec!["bit", "natural"];

    vec![
        ("empty line", a("  |"), names.clone()),
        ("assignment being typed", a("  rst <= co|"), names.clone()),
        ("selected name", a("  rst <= rec.|;"), field.clone()),
        ("selected name, no semicolon", a("  rst <= rec.|"), field.clone()),
        ("selected name with a prefix", a("  rst <= rec.f|"), field.clone()),
        (
            "selected name before a statement",
            a("  rst <= rec.|\n  count <= (others => '0');"),
            field.clone(),
        ),
        (
            "open parenthesis in the statement before",
            a("  rst <= func(clk;\n  rst <= co|"),
            names.clone(),
        ),
        (
            "no semicolon after the statement before",
            a("  rst <= func(clk)\n  rst <= co|;"),
            names.clone(),
        ),
        (
            "if without end if",
            a("  process (clk) begin\n    if clk = '1' then\n      rst <= co|\n  end process;"),
            names.clone(),
        ),
        (
            "statement being typed in an if",
            a("  process (clk) begin\n    if clk = '1' then\n      rst <= co|\n    end if;\n  end process;"),
            names.clone(),
        ),
        (
            "condition being typed",
            a("  process (clk) begin\n    if fu|\n  end process;"),
            names.clone(),
        ),
        (
            "open if at the end of the architecture",
            a("  process (clk) begin\n    if clk = '1' then\n      rst <= co|"),
            names.clone(),
        ),
        (
            "declaration that does not parse",
            d("  signal x : ;", "  rst <= co|"),
            names.clone(),
        ),
        (
            "declaration being typed",
            d("  signal x : bi|", ""),
            vec!["bit", "rec_t", "state_t"],
        ),
        (
            "text after the architecture",
            a("  rst <= co|") + "\npsl property p;\n",
            names.clone(),
        ),
        (
            "text before the first design unit",
            format!("foo bar;\n{}", a("  rst <= co|")),
            names.clone(),
        ),
        (
            "error in the port list",
            t(&TOP.replace("bit);", "bit;);"), "  rst <= co|"),
            vec!["rst", "clk"],
        ),
        (
            "entity without end",
            t(&TOP.replace("end entity;\n", ""), "  rst <= co|"),
            vec!["rst", "clk"],
        ),
        (
            "illegal character in the statement before",
            a("  rst <= $;\n  rst <= co|"),
            names.clone(),
        ),
        (
            "string without end quote in the statement before",
            a("  assert false report \"abc;\n  rst <= co|"),
            names.clone(),
        ),
        (
            "string without end quote before the cursor",
            a("  assert rst = '1' report \"abc & |"),
            names.clone(),
        ),
        (
            "architecture without end",
            a("  rst <= co|").replace("end architecture;\n", ""),
            names.clone(),
        ),
        (
            "architecture without begin",
            a("  rst <= |").replace("begin\n", ""),
            names.clone(),
        ),
        (
            "architecture without is",
            a("  rst <= |").replace("of ent is", "of ent"),
            names.clone(),
        ),
        (
            "use clause being typed",
            format!("use work.|\n\n{}", t(TOP, "")),
            vec!["pkg", "ent"],
        ),
        ("attribute", a("  rst <= count'|"), vec!["event"]),
        (
            "port map being typed",
            a("  u : entity work.sub port map (|"),
            vec!["sub_clk", "sub_rst"],
        ),
        (
            "second association of a port map",
            a("  u : entity work.sub port map (sub_clk => clk, |"),
            vec!["sub_rst"],
        ),
        (
            "generic map without closing parenthesis",
            a("  u : entity work.sub\n    generic map (width => 8\n    port map (sub_clk => |"),
            names.clone(),
        ),
        ("formal of a port map", a("  u : entity work.sub port map (|);"), vec!["sub_clk"]),
        (
            "actual of a port map",
            a("  u : entity work.sub port map (sub_clk => c|);"),
            names.clone(),
        ),
        ("first argument", a("  rst <= func(co|, 8);"), names.clone()),
        ("second argument", a("  rst <= func(1, co|);"), names.clone()),
        ("expression in parentheses", a("  rst <= (r|);"), names.clone()),
        ("open parenthesis at the cursor", a("  rst <= (rst and |"), names.clone()),
        ("aggregate", a("  count <= (others => r|);"), names.clone()),
        (
            "condition in parentheses",
            p("    if (r|) then\n    end if;"),
            in_process.clone(),
        ),
        ("variable of the process", p("    var := |;"), in_process.clone()),
        (
            "if without end if yet",
            p("    if clk = '1' then\n      rst <= |"),
            in_process.clone(),
        ),
        ("condition without then", p("    if cl|"), in_process.clone()),
        (
            "condition being typed above end if",
            p("    if rst = |\n    end if;"),
            in_process.clone(),
        ),
        (
            "elsif being typed",
            p("    if rst = '1' then\n      var := '0';\n    elsif r|"),
            in_process.clone(),
        ),
        (
            "case without end case",
            p("    case rst is\n      when '0' => rst <= |"),
            in_process.clone(),
        ),
        (
            "choice being typed",
            p("    case rst is\n      when |\n    end case;"),
            in_process.clone(),
        ),
        (
            "loop without end loop",
            p("    for i in 0 to 3 loop\n      rst <= |"),
            in_process.clone(),
        ),
        ("range of a loop being typed", p("    for i in |"), in_process.clone()),
        ("wait being typed", p("    wait until |"), in_process.clone()),
        (
            "end if without an if",
            p("    rst <= '0';\n    end if;\n    rst <= |"),
            in_process.clone(),
        ),
        (
            "process without end process",
            a("  process (clk) begin\n    rst <= |"),
            names.clone(),
        ),
        (
            "generate without end generate",
            a("  g : if true generate\n    rst <= |"),
            names.clone(),
        ),
        (
            "instantiation without semicolon",
            a("  u : entity work.sub port map (sub_clk => clk)\n  rst <= |"),
            names.clone(),
        ),
        ("stray token before the statement", a("  );\n  rst <= |"), names.clone()),
        ("stray begin", a("  begin\n  rst <= |"), names.clone()),
        (
            "signal declaration without type",
            d("  signal x", "  rst <= |"),
            names.clone(),
        ),
        ("type declaration being typed", d("  type t is (", "  rst <= |"), names.clone()),
        ("subtype being typed", d("  subtype s is", "  rst <= |"), names.clone()),
        (
            "open parenthesis in a declaration",
            d("  signal x : bit_vector(7 downto 0;", "  rst <= |"),
            names.clone(),
        ),
        (
            "component without end component",
            d("  component c is\n    port (a : in bit);", "  rst <= |"),
            names.clone(),
        ),
        (
            "function without end",
            d("  function f(a : bit) return bit is\n  begin\n    return |", ""),
            names.clone(),
        ),
        (
            "record without end record",
            d("  type r2 is record\n    a : bi|", ""),
            vec!["bit", "rec_t"],
        ),
        (
            "port being typed",
            t(&TOP.replace("bit);", "bit;\n    d : in bi|);"), ""),
            types.clone(),
        ),
        (
            "port without type",
            t(&TOP.replace("bit);", "bit;\n    d : in |);"), ""),
            types.clone(),
        ),
        (
            "port list without closing parenthesis",
            t(&TOP.replace("bit);", "bit;\n    d : in bi|"), ""),
            types.clone(),
        ),
        (
            "generic clause being typed",
            t(&TOP.replace("  port", "  generic (w : nat|\n  port"), ""),
            types.clone(),
        ),
        (
            "entity being typed at the end of the file",
            a("") + "\nentity e2 is\n  port (a : in bi|",
            types.clone(),
        ),
        (
            "use of a missing package",
            format!("use work.nopkg.all;\n{}", a("  rst <= |")),
            names.clone(),
        ),
        (
            "use of a library that is not declared",
            format!("use foo.bar.all;\n{}", a("  rst <= |")),
            names.clone(),
        ),
        (
            "signal of an unknown type",
            d("  signal bad : nope_t;", "  rst <= |"),
            names.clone(),
        ),
        ("duplicate declaration", d("  signal rst : bit;", "  rst <= |"), names.clone()),
        (
            "constant with an unknown name in its value",
            d("  constant bad : integer := nope + 1;", "  rst <= |"),
            names.clone(),
        ),
        (
            "type error in another statement",
            a("  count <= rst;\n  rst <= |"),
            names.clone(),
        ),
        // The port itself is not declared without its type
        (
            "port of an unknown type",
            t(&TOP.replace("in bit", "in nope_t"), "  rst <= |"),
            vec!["rst", "const"],
        ),
        (
            "instantiation of an unknown entity",
            a("  u : entity work.nope port map (a => rst);\n  rst <= |"),
            names.clone(),
        ),
        (
            "illegal character, then a selected name",
            a("  rst <= $;\n  rst <= rec.|;"),
            field.clone(),
        ),
        (
            "package: parameter being typed",
            "use work.pkg.all;\n\npackage p is\n  function helper(a : bi|\nend package;\n".to_owned(),
            vec!["bit", "const"],
        ),
        (
            "package: constant being typed",
            "use work.pkg.all;\n\npackage p is\n  constant c : bi|\nend package;\n".to_owned(),
            vec!["bit", "const"],
        ),
        (
            "package body: open if in a function",
            "\
package p is
  function helper(a : bit) return bit;
end package;

package body p is
  function helper(a : bit) return bit is
  begin
    if a = '1' then
      return |
  end function;
end package body;
"
            .to_owned(),
            vec!["helper", "bit"],
        ),
        // The declarations of a design unit that is not analysed are not known
        (
            "architecture of a missing entity",
            a("  rst <= |").replace("of ent is", "of nope is"),
            vec!["const", "func", "bit"],
        ),
        (
            "package body without its package",
            "\
use work.pkg.all;

package body pb is
  function helper return boolean is
  begin
    return |;
  end;
end package body;
"
            .to_owned(),
            vec!["const", "func", "boolean"],
        ),
    ]
}

#[test]
fn states_of_a_file_that_is_edited() {
    let failures: Vec<_> = states()
        .into_iter()
        .filter_map(|(state, text, names)| {
            let missing = not_offered(&text, &names);
            (!missing.is_empty()).then(|| format!("{missing:?} for: {state}"))
        })
        .collect();
    assert!(failures.is_empty(), "Not offered:\n{}", failures.join("\n"));
}

#[test]
fn selected_name_of_an_unknown_type() {
    // Nothing is known about what can be selected
    let text = "\
architecture rtl of ent is
  signal bad : nope_t;
begin
  clk <= bad.|
end architecture;
";
    assert_eq!(complete(text), Vec::<String>::new());
}
