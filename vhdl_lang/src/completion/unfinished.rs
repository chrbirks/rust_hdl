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
";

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
fn after_a_design_unit_that_ends_too_early() {
    // The `end;` ends the architecture, not the process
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
    end;
    sig <= |
";
    assert_offers(text, &["sig", "clk", "const", "bit", "work"]);
    assert_offers_not(text, &["other_const"]);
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
