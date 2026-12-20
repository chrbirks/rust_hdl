// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Christian Birk Sørensen

//! The declaration and expanded type shown by hover and `vhdl_ls.describeType`

use crate::vhdl_server::file_report::DESCRIBE_TYPE;
use crate::vhdl_server::VHDLServer;
use lsp_types::Url;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use vhdl_lang::{EntRef, Position, TypeTree};

/// A declaration with its type tree, if the tree tells more than the declaration
pub(crate) struct Description {
    pub declaration: String,
    pub tree: Option<TypeTree>,
}

impl Description {
    /// The declaration, a blank line and the tree cut at `max_lines`
    pub fn text(&self, max_lines: Option<usize>) -> String {
        match &self.tree {
            Some(tree) => format!("{}\n\n{}", self.declaration, tree.render(max_lines)),
            None => self.declaration.clone(),
        }
    }
}

impl VHDLServer {
    pub(crate) fn describe(&self, ent: EntRef<'_>) -> Option<Description> {
        Some(Description {
            declaration: self.project.format_declaration(ent)?,
            tree: self
                .project
                .type_tree(ent)
                .filter(|tree| tree.has_details()),
        })
    }

    /// `vhdl_ls.describeType` with `{ "path", "line", "character" }`
    pub(crate) fn describe_type_command(&self, arguments: &[Value]) -> Result<Value, String> {
        let argument = arguments
            .first()
            .ok_or("missing argument: { \"path\", \"line\", \"character\" }")?;
        let path = argument
            .get("path")
            .and_then(Value::as_str)
            .ok_or("expected an object with 'path', 'line' and 'character'")?;
        let path = if path.starts_with("file://") {
            Url::parse(path)
                .ok()
                .and_then(|uri| uri.to_file_path().ok())
                .ok_or_else(|| format!("not a valid file URI: {path}"))?
        } else {
            PathBuf::from(path)
        };
        let root = self.config_file.as_deref().and_then(Path::parent);
        let path = match root {
            Some(root) if path.is_relative() => root.join(path),
            _ => path,
        };
        let number = |name: &str| {
            argument
                .get(name)
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .ok_or_else(|| format!("'{name}' must be a non-negative integer"))
        };
        let position = Position::new(number("line")?, number("character")?);

        let source = self
            .project
            .get_source(&path)
            .ok_or_else(|| format!("not a file of the project: {}", path.display()))?;
        let description = self
            .project
            .find_declaration(&source, position)
            .and_then(|ent| self.describe(ent))
            .ok_or_else(|| {
                format!(
                    "no declaration at {}:{}:{}",
                    path.display(),
                    position.line + 1,
                    position.character + 1
                )
            })?;
        Ok(json!({
            "command": DESCRIBE_TYPE,
            "text": description.text(None),
            "declaration": description.declaration,
            "tree": description.tree.map(|tree| tree.root),
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::vhdl_server::file_report::tests::text;
    use crate::vhdl_server::tests::{
        expect_loaded_config_messages, initialize_server, setup_server, temp_root_uri,
        write_config, write_file,
    };
    use lsp_types::ExecuteCommandParams;
    use pretty_assertions::assert_eq;

    /// A project with ieee and a package of records
    pub(crate) struct TypeFixture {
        _tempdir: tempfile::TempDir,
        pub server: VHDLServer,
        pub uri: Url,
        pub path: String,
    }

    impl TypeFixture {
        /// The line of `signal big_s`, whose tree has 51 lines
        pub const BIG_LINE: u32 = 62;

        pub fn new() -> TypeFixture {
            let (mock, mut server) = setup_server();
            let (tempdir, root_uri) = temp_root_uri();
            let elements: String = (0..50)
                .map(|idx| format!("    e{idx:02} : bit_vector(1 downto 0);\n"))
                .collect();
            let uri = write_file(
                &root_uri,
                "pkg.vhd",
                format!(
                    "\
library ieee;
use ieee.std_logic_1164.all;

package pkg is
  type pair_t is record
    lo : std_logic_vector(3 downto 0);
    hi : std_logic;
  end record;
  signal pair_s : pair_t;
  signal plain_s : std_logic;
  type big_t is record
{elements}  end record;
  signal big_s : big_t;
end package;
"
                ),
            );
            let libraries = concat!(env!("CARGO_MANIFEST_DIR"), "/../vhdl_libraries");
            let config_uri = write_config(
                &root_uri,
                format!(
                    "[libraries]\n\
                     std.files = ['{libraries}/std/*.vhd']\n\
                     std.is_third_party = true\n\
                     ieee.files = ['{libraries}/ieee2008/std_logic_1164*.vhdl']\n\
                     ieee.is_third_party = true\n\
                     lib.files = ['*.vhd']\n"
                ),
            );
            expect_loaded_config_messages(&mock, &config_uri);
            initialize_server(&mut server, root_uri);
            let path = uri.to_file_path().unwrap().to_str().unwrap().to_owned();
            TypeFixture {
                _tempdir: tempdir,
                server,
                uri,
                path,
            }
        }

        pub fn run(&mut self, arguments: Vec<Value>) -> Value {
            self.server
                .execute_command(&ExecuteCommandParams {
                    command: DESCRIBE_TYPE.to_owned(),
                    arguments,
                    work_done_progress_params: Default::default(),
                })
                .unwrap()
        }

        pub fn describe(&mut self, line: u32, character: u32) -> Value {
            let path = self.path.clone();
            self.run(vec![
                json!({ "path": path, "line": line, "character": character }),
            ])
        }
    }

    #[test]
    fn describes_the_type_at_a_position() {
        let mut fx = TypeFixture::new();
        let result = fx.describe(8, 10);
        assert_eq!(
            result,
            json!({
                "command": DESCRIBE_TYPE,
                "declaration": "signal pair_s : pair_t;",
                "text": "\
signal pair_s : pair_t;

pair_s : pair_t                       -- 5 bits
├─ lo : std_logic_vector(3 downto 0)  -- 4 bits
└─ hi : std_logic",
                "tree": {
                    "label": "pair_s",
                    "mode": null,
                    "subtype": "pair_t",
                    "resolved": [],
                    "bits": "5 bits",
                    "children": [
                        {
                            "label": "lo",
                            "mode": null,
                            "subtype": "std_logic_vector(3 downto 0)",
                            "resolved": [],
                            "bits": "4 bits",
                            "children": [],
                        },
                        {
                            "label": "hi",
                            "mode": null,
                            "subtype": "std_logic",
                            "resolved": [],
                            "bits": null,
                            "children": [],
                        },
                    ],
                },
            })
        );
    }

    #[test]
    fn declaration_without_details_has_no_tree() {
        let mut fx = TypeFixture::new();
        let result = fx.describe(9, 10);
        assert_eq!(text(&result), "signal plain_s : std_logic;");
        assert_eq!(result["declaration"], "signal plain_s : std_logic;");
        assert_eq!(result["tree"], Value::Null);
    }

    #[test]
    fn the_command_is_not_cut() {
        let mut fx = TypeFixture::new();
        let result = fx.describe(TypeFixture::BIG_LINE, 10);
        // Declaration, blank line, root and 50 elements
        assert_eq!(text(&result).lines().count(), 53);
        assert!(!text(&result).contains("more lines"));
    }

    #[test]
    fn errors() {
        let mut fx = TypeFixture::new();
        let error = |result: Value| {
            let error = result["error"].as_str().unwrap().to_owned();
            assert_eq!(text(&result), format!("error: {error}\n"));
            error
        };
        // Nothing declared at the position
        let path = fx.path.clone();
        assert_eq!(
            error(fx.describe(2, 0)),
            format!("no declaration at {path}:3:1")
        );
        assert_eq!(
            error(fx.describe(1000, 0)),
            format!("no declaration at {path}:1001:1")
        );
        // A file that is not part of the project
        let missing = Path::new(&path).with_file_name("missing.vhd");
        let missing = missing.to_str().unwrap();
        let result = fx.run(vec![json!({ "path": missing, "line": 0, "character": 0 })]);
        assert_eq!(
            error(result),
            format!("not a file of the project: {missing}")
        );
        // Bad arguments
        for (arguments, expected) in [
            (
                vec![],
                "missing argument: { \"path\", \"line\", \"character\" }",
            ),
            (
                vec![json!("pkg.vhd")],
                "expected an object with 'path', 'line' and 'character'",
            ),
            (
                vec![json!({ "path": path, "character": 0 })],
                "'line' must be a non-negative integer",
            ),
            (
                vec![json!({ "path": path, "line": 0, "character": -1 })],
                "'character' must be a non-negative integer",
            ),
        ] {
            assert_eq!(error(fx.run(arguments)), expected);
        }
    }
}
