// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

//! Completion in code that is being written, and is therefore not correct.

use crate::analysis::tests::LibraryBuilder;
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

#[track_caller]
fn assert_offers(text: &str, names: &[&str]) {
    let offered = complete(text);
    for name in names {
        assert!(
            offered.iter().any(|other| other == name),
            "`{name}` is not offered in:\n{text}"
        );
    }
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
