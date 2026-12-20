// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

//! Commands that report which files the running server analyzes, and why

use crate::vhdl_server::{VHDLServer, ANONYMOUS_LIBRARY};
use lsp_types::{ExecuteCommandParams, Url};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use vhdl_lang::{FileInventory, FileReport, FileStatus, Hint, DEFAULT_EXTENSIONS};

pub const LIST_ANALYZED_FILES: &str = "vhdl_ls.listAnalyzedFiles";
pub const LIST_EXCLUDED_FILES: &str = "vhdl_ls.listExcludedFiles";
pub const EXPLAIN_PATH: &str = "vhdl_ls.explainPath";

pub const RELOAD_PROJECT: &str = "vhdl_ls.reloadProject";
pub const DESCRIBE_TYPE: &str = "vhdl_ls.describeType";

pub const COMMANDS: [&str; 5] = [
    LIST_ANALYZED_FILES,
    LIST_EXCLUDED_FILES,
    EXPLAIN_PATH,
    RELOAD_PROJECT,
    DESCRIBE_TYPE,
];

const CONFIG_CHANGED: &str = "The configuration on disk differs from the one that the running \
     server has loaded. The report reflects the loaded configuration; run the command \
     vhdl_ls.reloadProject or restart the server to load it.";

/// The argument of the `vhdl_ls.explainPath` command
struct ExplainArgs {
    path: PathBuf,
    extensions: Vec<String>,
}

/// What the running server and the configuration files say about a file
struct LiveFile {
    /// The status according to the loaded configuration and the files that are loaded
    report: FileReport,
    /// The libraries in which the running server holds the file
    loaded_in: Option<Vec<String>>,
    /// Findings about the state of the server being out of date
    stale: Vec<String>,
    /// The status after reloading, if the configuration on disk has changed
    on_disk: Option<FileReport>,
}

impl LiveFile {
    fn is_non_project(&self) -> bool {
        self.loaded_in
            .as_ref()
            .is_some_and(|libraries| *libraries == [ANONYMOUS_LIBRARY])
    }

    fn to_json(&self) -> Value {
        let mut value = serde_json::to_value(&self.report).unwrap_or_default();
        value["loaded"] = json!(self.loaded_in.is_some());
        value["loaded_libraries"] = json!(self.loaded_in.clone().unwrap_or_default());
        value["non_project"] = json!(self.is_non_project());
        value["stale"] = json!(self.stale);
        if let Some(on_disk) = &self.on_disk {
            value["on_disk"] = serde_json::to_value(on_disk).unwrap_or_default();
        }
        value
    }

    fn to_text(&self) -> String {
        let mut text = self.report.to_string();
        match &self.loaded_in {
            Some(_) if self.is_non_project() => {
                let _ = writeln!(
                    text,
                    "  the running server analyzes it as a file outside of the project, \
                     in the anonymous library '{ANONYMOUS_LIBRARY}'"
                );
            }
            Some(libraries) => {
                let _ = writeln!(
                    text,
                    "  loaded by the running server in library {}",
                    libraries
                        .iter()
                        .map(|l| format!("'{l}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            None => {
                let _ = writeln!(text, "  not loaded by the running server");
            }
        }
        for stale in self.stale.iter() {
            let _ = writeln!(text, "  stale: {stale}");
        }
        text
    }
}

fn status_name(status: &FileStatus) -> &'static str {
    match status {
        FileStatus::Analyzed { .. } => "analyzed",
        FileStatus::LoadFailed { .. } => "included, but not loaded",
        FileStatus::Excluded { .. } => "excluded",
        FileStatus::Unlisted => "not listed",
        FileStatus::Missing => "missing",
    }
}

/// The server state that the file reports are derived from
struct LiveState<'a> {
    server: &'a VHDLServer,
    /// Files matched by the loaded configuration
    inventory: FileInventory,
    /// Files matched by the configuration on disk, if it differs from the loaded one
    on_disk: Option<FileInventory>,
    /// The files that the running server holds, with their libraries
    loaded: BTreeMap<PathBuf, Vec<String>>,
}

impl<'a> LiveState<'a> {
    fn new(server: &'a VHDLServer) -> LiveState<'a> {
        let root = server.config_file.as_deref().and_then(Path::parent);
        let loaded_config = server.project.config();
        let config_on_disk = server.read_config_quietly();
        LiveState {
            server,
            inventory: FileInventory::from_config(loaded_config, root),
            on_disk: (config_on_disk != *loaded_config)
                .then(|| FileInventory::from_config(&config_on_disk, root)),
            loaded: server
                .project
                .files()
                .map(|file| (file.file_name().to_owned(), file.library_names()))
                .collect(),
        }
    }

    fn config_changed(&self) -> bool {
        self.on_disk.is_some()
    }

    fn explain(&self, path: &Path, extensions: &[String]) -> LiveFile {
        let mut report = self.inventory.status_of(path, extensions);
        // The server may hold the file under the path of the configuration instead
        let known_as = report.hints.iter().find_map(|hint| match hint {
            Hint::KnownAs { path } => Some(path),
            _ => None,
        });
        let loaded_in = self
            .loaded
            .get(&report.path)
            .or_else(|| self.loaded.get(known_as?))
            .cloned();
        let mut stale = Vec::new();

        let is_project_file = loaded_in
            .as_ref()
            .is_some_and(|libraries| *libraries != [ANONYMOUS_LIBRARY]);
        match std::mem::replace(&mut report.status, FileStatus::Missing) {
            FileStatus::Analyzed { libraries, .. } if !is_project_file => {
                stale.push(
                    "the loaded configuration includes this file, but it was not there or not \
                     readable when the server loaded the project; run the command \
                     vhdl_ls.reloadProject or restart the server to load it"
                        .to_owned(),
                );
                report.status = FileStatus::LoadFailed { libraries };
            }
            status => {
                if is_project_file && !status.is_analyzed() {
                    stale.push(format!(
                        "the running server still analyzes this file, although it is now {}; \
                         files or folders have changed since the server loaded the project. \
                         Run the command vhdl_ls.reloadProject to follow them",
                        status_name(&status)
                    ));
                }
                report.status = status;
            }
        }

        let on_disk = self.on_disk.as_ref().map(|on_disk| {
            let on_disk = on_disk.status_of(path, extensions);
            let now = status_name(&on_disk.status);
            if is_project_file != on_disk.status.is_analyzed() || status_name(&report.status) != now
            {
                stale.push(format!(
                    "the configuration on disk has changed; after a reload this file is {now}"
                ));
            }
            on_disk
        });

        LiveFile {
            report,
            loaded_in,
            stale,
            on_disk,
        }
    }

    fn result(&self, command: &str, mut body: Value, text: String) -> Value {
        let config_file = self.server.config_file.as_ref();
        body["command"] = json!(command);
        body["config_file"] = json!(config_file.map(|file| file.to_string_lossy()));
        body["config_changed"] = json!(self.config_changed());
        body["text"] = json!(match self.config_changed() {
            true => format!("warning: {CONFIG_CHANGED}\n\n{text}"),
            false => text,
        });
        body
    }

    fn list_analyzed(&self) -> Value {
        let mut text = String::new();
        let mut by_library = BTreeMap::<&str, Vec<&Path>>::new();
        for (path, libraries) in self.loaded.iter() {
            for library in libraries {
                by_library.entry(library).or_default().push(path);
            }
        }
        for (library, files) in by_library.iter() {
            let note = match *library == ANONYMOUS_LIBRARY {
                true => " (opened files outside of the project)",
                false => "",
            };
            let _ = writeln!(text, "library '{library}'{note}: {} loaded", files.len());
            for file in files {
                let _ = writeln!(text, "  {}", file.display());
            }
        }
        let _ = writeln!(
            text,
            "{} files loaded by the running server",
            self.loaded.len()
        );

        // Files that the configuration includes but the server does not hold
        let not_loaded: Vec<_> = self
            .inventory
            .analyzed()
            .filter(|report| !self.loaded.contains_key(&report.path))
            .map(|report| report.path)
            .collect();
        if !not_loaded.is_empty() {
            let _ = writeln!(
                text,
                "\n{} files are included by the loaded configuration but not loaded; they were \
                 added after the server loaded the project or cannot be read:",
                not_loaded.len()
            );
            for file in not_loaded.iter() {
                let _ = writeln!(text, "  {}", file.display());
            }
        }

        let files: Vec<_> = self
            .loaded
            .iter()
            .map(|(path, libraries)| {
                json!({
                    "path": path.to_string_lossy(),
                    "libraries": libraries,
                    "non_project": *libraries == [ANONYMOUS_LIBRARY],
                })
            })
            .collect();
        let not_loaded: Vec<_> = not_loaded.iter().map(|p| p.to_string_lossy()).collect();
        self.result(
            LIST_ANALYZED_FILES,
            json!({ "files": files, "not_loaded": not_loaded }),
            text,
        )
    }

    fn list_excluded(&self) -> Value {
        let excluded: Vec<_> = self.inventory.excluded().collect();
        let mut text: String = excluded.iter().map(FileReport::to_string).collect();
        let _ = writeln!(text, "{} files excluded", excluded.len());
        self.result(LIST_EXCLUDED_FILES, json!({ "files": excluded }), text)
    }

    fn explain_path(&self, args: &ExplainArgs) -> Value {
        if !args.path.is_dir() {
            let file = self.explain(&args.path, &args.extensions);
            return self.result(
                EXPLAIN_PATH,
                json!({ "file": file.to_json() }),
                file.to_text(),
            );
        }

        let files: Vec<_> = self
            .inventory
            .scan_dir(&args.path, &args.extensions)
            .iter()
            .map(|report| self.explain(&report.path, &args.extensions))
            .collect();
        let count = |pred: fn(&FileStatus) -> bool| {
            files
                .iter()
                .filter(|file| pred(&file.report.status))
                .count()
        };
        // The files that are neither analyzed nor excluded, or whose state is out of date
        let (unlisted, rest): (Vec<_>, Vec<_>) = files.iter().partition(|file| {
            !file.report.status.is_analyzed() && !file.report.status.is_excluded()
        });
        let stale: Vec<_> = rest.into_iter().filter(|f| !f.stale.is_empty()).collect();

        let mut text = format!(
            "{}: {} analyzed, {} excluded, {} neither (files with extension {})\n",
            args.path.display(),
            count(FileStatus::is_analyzed),
            count(FileStatus::is_excluded),
            unlisted.len(),
            args.extensions.join(", ")
        );
        for file in unlisted.iter().chain(stale.iter()) {
            for line in file.to_text().lines() {
                let _ = writeln!(text, "  {line}");
            }
        }
        let to_json = |files: &[&LiveFile]| files.iter().map(|f| f.to_json()).collect::<Vec<_>>();
        self.result(
            EXPLAIN_PATH,
            json!({
                "folder": {
                    "path": args.path.to_string_lossy(),
                    "analyzed": count(FileStatus::is_analyzed),
                    "excluded": count(FileStatus::is_excluded),
                    "unlisted": to_json(&unlisted),
                    "stale": to_json(&stale),
                }
            }),
            text,
        )
    }
}

impl VHDLServer {
    /// Load the configuration and the files again, for what the client does not watch
    fn reload_project_command(&mut self) -> Value {
        self.reload_project();
        let files = self.project.files().count();
        json!({
            "command": RELOAD_PROJECT,
            "files": files,
            "text": format!("Reloaded the project: {files} files are loaded.\n"),
        })
    }

    /// The path is a string or an object with `path` or `uri`, and optionally `extensions`.
    /// A path may be a `file://` URI; a relative path is relative to the workspace root.
    fn explain_args(&self, arguments: &[Value]) -> Result<ExplainArgs, String> {
        let argument = arguments.first().ok_or("missing argument: path")?;
        let path = argument
            .as_str()
            .or_else(|| argument.get("path")?.as_str())
            .or_else(|| argument.get("uri")?.as_str())
            .ok_or("expected a path, or an object with 'path' or 'uri'")?;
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

        let extensions = match argument.get("extensions") {
            None | Some(Value::Null) => DEFAULT_EXTENSIONS.map(str::to_owned).to_vec(),
            Some(extensions) => serde_json::from_value(extensions.clone())
                .map_err(|_| "'extensions' must be an array of strings")?,
        };
        Ok(ExplainArgs { path, extensions })
    }

    /// Returns an object with the report as data and as readable `text`,
    /// or with `error` if the command cannot be executed.
    pub fn execute_command(&mut self, params: &ExecuteCommandParams) -> Option<Value> {
        if params.command == RELOAD_PROJECT {
            return Some(self.reload_project_command());
        }
        let state = LiveState::new(self);
        let result = match params.command.as_str() {
            LIST_ANALYZED_FILES => Ok(state.list_analyzed()),
            LIST_EXCLUDED_FILES => Ok(state.list_excluded()),
            EXPLAIN_PATH => self
                .explain_args(&params.arguments)
                .map(|args| state.explain_path(&args)),
            DESCRIBE_TYPE => self.describe_type_command(&params.arguments),
            command => Err(format!("unknown command: {command}")),
        };
        Some(result.unwrap_or_else(|err| {
            json!({ "command": params.command, "error": err, "text": format!("error: {err}\n") })
        }))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::rpc_channel::test_support::RpcMock;
    use crate::vhdl_server::tests::{
        expect_loaded_config_messages, initialize_server, setup_server, temp_root_uri,
        write_config, write_file,
    };
    use lsp_types::{
        DidCloseTextDocumentParams, DidOpenTextDocumentParams, TextDocumentIdentifier,
        TextDocumentItem,
    };
    use pretty_assertions::assert_eq;
    use std::rc::Rc;

    const CONFIG: &str = "
[libraries]
lib.files = ['src/**/*.vhd', 'tb/*.vhd']
lib.exclude = ['src/old/**/*.vhd']
";

    pub(crate) struct Fixture {
        _tempdir: tempfile::TempDir,
        pub mock: Rc<RpcMock>,
        pub server: VHDLServer,
        pub root_uri: Url,
        pub root: PathBuf,
    }

    impl Fixture {
        /// A server that has loaded `CONFIG` with files in subfolders
        pub fn new() -> Fixture {
            let (mock, server) = setup_server();
            let (tempdir, root_uri) = temp_root_uri();
            let root = root_uri.to_file_path().unwrap();
            let fixture = Fixture {
                _tempdir: tempdir,
                mock: mock.clone(),
                server,
                root_uri: root_uri.clone(),
                root,
            };
            for file in [
                "src/top.vhd",
                "src/sub/deep/leaf.vhd",
                "src/old/legacy.vhd",
                "src/old/deep/legacy2.vhd",
                "tb/tb_top.vhd",
                "tb/sub/tb_leaf.vhd",
                "doc/notes.vhd",
            ] {
                fixture.write(file);
            }
            let config_uri = write_config(&root_uri, CONFIG);
            expect_loaded_config_messages(&mock, &config_uri);
            let mut fixture = fixture;
            initialize_server(&mut fixture.server, root_uri);
            fixture
        }

        /// Write an entity that is named after the file
        pub fn write(&self, file: &str) -> Url {
            let path = self.root.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let name = path.file_stem().unwrap().to_str().unwrap();
            write_file(
                &self.root_uri,
                file,
                format!("entity {name} is\nend entity;\n"),
            )
        }

        pub fn path(&self, file: &str) -> String {
            self.root.join(file).to_str().unwrap().to_owned()
        }

        pub fn uri(&self, file: &str) -> Url {
            Url::from_file_path(self.root.join(file)).unwrap()
        }

        /// Open the file in the editor with the given text
        pub fn open(&mut self, file: &str, text: &str) {
            self.server
                .text_document_did_open_notification(&DidOpenTextDocumentParams {
                    text_document: TextDocumentItem {
                        uri: self.uri(file),
                        language_id: "vhdl".to_owned(),
                        version: 0,
                        text: text.to_owned(),
                    },
                });
        }

        pub fn close(&mut self, file: &str) {
            self.server
                .text_document_did_close_notification(&DidCloseTextDocumentParams {
                    text_document: TextDocumentIdentifier {
                        uri: self.uri(file),
                    },
                });
        }

        /// The first line of the file as the server holds it
        pub fn first_line(&self, file: &str) -> Option<String> {
            let source = self.server.project.get_source(&self.root.join(file))?;
            let contents = source.contents();
            Some(
                contents
                    .get_line(0)
                    .unwrap_or_default()
                    .trim_end()
                    .to_owned(),
            )
        }

        pub fn run(&mut self, command: &str, arguments: Vec<Value>) -> Value {
            let params = ExecuteCommandParams {
                command: command.to_owned(),
                arguments,
                work_done_progress_params: Default::default(),
            };
            self.server.execute_command(&params).unwrap()
        }

        pub fn explain(&mut self, file: &str) -> Value {
            let path = self.path(file);
            self.run(EXPLAIN_PATH, vec![json!(path)])
        }
    }

    pub(crate) fn text(result: &Value) -> &str {
        result["text"].as_str().unwrap()
    }

    pub(crate) fn names(files: &Value) -> Vec<String> {
        let name = |file: &Value| {
            let path = file.get("path").unwrap_or(file).as_str().unwrap();
            let name = Path::new(path).file_name().unwrap();
            name.to_str().unwrap().to_owned()
        };
        files.as_array().unwrap().iter().map(name).collect()
    }

    #[test]
    fn commands_are_advertised() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        mock.expect_error_contains("missing vhdl_ls.toml");
        mock.expect_warning_contains("Without library mapping");
        #[allow(deprecated)]
        let result = server.initialize_request(lsp_types::InitializeParams {
            root_uri: Some(root_uri),
            ..Default::default()
        });
        assert_eq!(
            result
                .capabilities
                .execute_command_provider
                .unwrap()
                .commands,
            vec![
                LIST_ANALYZED_FILES,
                LIST_EXCLUDED_FILES,
                EXPLAIN_PATH,
                RELOAD_PROJECT,
                DESCRIBE_TYPE
            ]
        );
    }

    #[test]
    fn explains_files_in_subfolders() {
        let mut fx = Fixture::new();

        let result = fx.explain("src/sub/deep/leaf.vhd");
        assert_eq!(result["config_changed"], false);
        assert_eq!(result["config_file"], fx.path("vhdl_ls.toml"));
        let file = &result["file"];
        assert_eq!(file["status"], "analyzed");
        assert_eq!(file["libraries"][0]["pattern"], fx.path("src/**/*.vhd"));
        assert_eq!(file["loaded"], true);
        assert_eq!(file["loaded_libraries"], json!(["lib"]));
        assert_eq!(file["non_project"], false);
        assert_eq!(file["stale"], json!([]));
        assert_eq!(file.get("on_disk"), None);
        assert!(text(&result).contains("leaf.vhd: analyzed"));
        assert!(text(&result).contains("loaded by the running server in library 'lib'"));
        assert!(!text(&result).contains("warning"));

        for excluded in ["src/old/legacy.vhd", "src/old/deep/legacy2.vhd"] {
            let result = fx.explain(excluded);
            let file = &result["file"];
            assert_eq!(file["status"], "excluded", "{excluded}");
            assert_eq!(
                file["excluded_by"][0]["pattern"],
                fx.path("src/old/**/*.vhd")
            );
            assert_eq!(file["loaded"], false);
            assert_eq!(file["stale"], json!([]));
            assert!(text(&result).contains("not loaded by the running server"));
        }

        // A subfolder that the pattern `tb/*.vhd` does not reach
        let result = fx.explain("tb/sub/tb_leaf.vhd");
        let file = &result["file"];
        assert_eq!(file["status"], "unlisted");
        assert_eq!(file["hints"][0]["hint"], "parent_folder");
        assert_eq!(file["loaded"], false);
        assert_eq!(file["stale"], json!([]));

        let result = fx.explain("src/nope.vhd");
        assert_eq!(result["file"]["status"], "missing");
    }

    #[test]
    fn path_argument_forms() {
        let mut fx = Fixture::new();
        let uri = Url::from_file_path(fx.root.join("src/top.vhd")).unwrap();
        for argument in [
            json!("src/top.vhd"),
            json!(uri.as_str()),
            json!({ "path": fx.path("src/top.vhd") }),
            json!({ "uri": uri.as_str(), "extensions": null }),
        ] {
            let result = fx.run(EXPLAIN_PATH, vec![argument.clone()]);
            assert_eq!(result["file"]["status"], "analyzed", "{argument}");
            let path = result["file"]["path"].as_str().unwrap();
            assert_eq!(Path::new(path), fx.root.join("src/top.vhd"));
        }
    }

    #[test]
    fn invalid_requests_return_an_error() {
        let mut fx = Fixture::new();
        let result = fx.run("vhdl_ls.nope", vec![]);
        assert_eq!(result["error"], "unknown command: vhdl_ls.nope");
        assert_eq!(text(&result), "error: unknown command: vhdl_ls.nope\n");

        let result = fx.run(EXPLAIN_PATH, vec![]);
        assert_eq!(result["error"], "missing argument: path");
        let result = fx.run(EXPLAIN_PATH, vec![json!(1)]);
        assert!(result["error"]
            .as_str()
            .unwrap()
            .contains("expected a path"));
        let result = fx.run(
            EXPLAIN_PATH,
            vec![json!({ "path": "src", "extensions": "vhd" })],
        );
        assert!(result["error"].as_str().unwrap().contains("extensions"));
    }

    #[test]
    fn explains_folders() {
        let mut fx = Fixture::new();
        let result = fx.run(EXPLAIN_PATH, vec![json!(fx.path(""))]);
        let folder = &result["folder"];
        assert_eq!(folder["analyzed"], 3);
        assert_eq!(folder["excluded"], 2);
        assert_eq!(names(&folder["unlisted"]), vec!["notes.vhd", "tb_leaf.vhd"]);
        assert_eq!(folder["stale"], json!([]));
        assert!(text(&result).contains("3 analyzed, 2 excluded, 2 neither"));
        assert!(text(&result).contains("tb_leaf.vhd: not listed"));

        let result = fx.run(EXPLAIN_PATH, vec![json!("src")]);
        assert_eq!(result["folder"]["analyzed"], 2);
        assert_eq!(result["folder"]["excluded"], 2);
        assert_eq!(result["folder"]["unlisted"], json!([]));

        let argument = json!({ "path": fx.path(""), "extensions": ["toml"] });
        let result = fx.run(EXPLAIN_PATH, vec![argument]);
        assert_eq!(names(&result["folder"]["unlisted"]), vec!["vhdl_ls.toml"]);
    }

    #[test]
    fn lists_loaded_and_excluded_files() {
        let mut fx = Fixture::new();
        let result = fx.run(LIST_ANALYZED_FILES, vec![]);
        assert_eq!(
            names(&result["files"]),
            vec!["leaf.vhd", "top.vhd", "tb_top.vhd"]
        );
        assert_eq!(result["files"][0]["libraries"], json!(["lib"]));
        assert_eq!(result["not_loaded"], json!([]));
        assert!(text(&result).contains("library 'lib': 3 loaded"));
        assert!(text(&result).contains("3 files loaded by the running server"));

        let result = fx.run(LIST_EXCLUDED_FILES, vec![]);
        assert_eq!(names(&result["files"]), vec!["legacy2.vhd", "legacy.vhd"]);
        assert_eq!(result["files"][0]["status"], "excluded");
        assert!(text(&result).contains("2 files excluded"));
    }

    #[test]
    fn configuration_changed_on_disk_without_reload() {
        let mut fx = Fixture::new();
        // The server is not notified about the change
        write_config(
            &fx.root_uri,
            "
[libraries]
lib.files = ['src/**/*.vhd', 'tb/**/*.vhd']
lib.exclude = ['src/sub/**/*.vhd']
",
        );

        // Not listed by the loaded configuration, included by the one on disk
        let result = fx.explain("tb/sub/tb_leaf.vhd");
        assert_eq!(result["config_changed"], true);
        assert!(text(&result).starts_with("warning: The configuration on disk differs"));
        let file = &result["file"];
        assert_eq!(file["status"], "unlisted");
        assert_eq!(file["loaded"], false);
        assert_eq!(file["on_disk"]["status"], "analyzed");
        assert_eq!(
            file["on_disk"]["libraries"][0]["pattern"],
            fx.path("tb/**/*.vhd")
        );
        assert_eq!(
            file["stale"],
            json!(["the configuration on disk has changed; after a reload this file is analyzed"])
        );
        assert!(text(&result).contains("stale: the configuration on disk has changed"));

        // Still analyzed by the running server, excluded by the configuration on disk
        let result = fx.explain("src/sub/deep/leaf.vhd");
        let file = &result["file"];
        assert_eq!(file["status"], "analyzed");
        assert_eq!(file["loaded"], true);
        assert_eq!(file["on_disk"]["status"], "excluded");
        assert_eq!(
            file["stale"],
            json!(["the configuration on disk has changed; after a reload this file is excluded"])
        );

        // Excluded by the loaded configuration, analyzed by the one on disk
        let result = fx.explain("src/old/deep/legacy2.vhd");
        assert_eq!(result["file"]["status"], "excluded");
        assert_eq!(result["file"]["on_disk"]["status"], "analyzed");

        // Same status in both configurations
        let result = fx.explain("src/top.vhd");
        assert_eq!(result["config_changed"], true);
        assert_eq!(result["file"]["on_disk"]["status"], "analyzed");
        assert_eq!(result["file"]["stale"], json!([]));

        // The lists report the loaded state and warn about the change
        let result = fx.run(LIST_ANALYZED_FILES, vec![]);
        assert_eq!(result["config_changed"], true);
        assert!(text(&result).starts_with("warning:"));
        assert_eq!(
            names(&result["files"]),
            vec!["leaf.vhd", "top.vhd", "tb_top.vhd"]
        );

        // Stale files of a folder are listed even though they are analyzed or excluded
        let result = fx.run(EXPLAIN_PATH, vec![json!("src")]);
        assert_eq!(result["folder"]["unlisted"], json!([]));
        assert_eq!(
            names(&result["folder"]["stale"]),
            vec!["legacy2.vhd", "legacy.vhd", "leaf.vhd"]
        );
    }

    #[test]
    fn unchanged_configuration_that_was_rewritten_is_not_stale() {
        let mut fx = Fixture::new();
        write_config(&fx.root_uri, format!("# comment\n{CONFIG}"));
        assert_eq!(fx.explain("src/top.vhd")["config_changed"], false);
    }

    #[test]
    fn file_added_after_the_project_was_loaded() {
        let mut fx = Fixture::new();
        fx.write("src/sub/new.vhd");

        let result = fx.explain("src/sub/new.vhd");
        assert_eq!(result["config_changed"], false);
        let file = &result["file"];
        assert_eq!(file["status"], "load_failed");
        assert_eq!(file["libraries"][0]["pattern"], fx.path("src/**/*.vhd"));
        assert_eq!(file["loaded"], false);
        assert!(file["stale"][0]
            .as_str()
            .unwrap()
            .contains("vhdl_ls.reloadProject"));
        assert!(text(&result).contains("new.vhd: included, but not loaded"));

        let result = fx.run(LIST_ANALYZED_FILES, vec![]);
        assert_eq!(
            names(&result["files"]),
            vec!["leaf.vhd", "top.vhd", "tb_top.vhd"]
        );
        assert_eq!(names(&result["not_loaded"]), vec!["new.vhd"]);
        assert!(text(&result).contains("1 files are included by the loaded configuration"));

        let result = fx.run(EXPLAIN_PATH, vec![json!("src")]);
        assert_eq!(result["folder"]["analyzed"], 2);
        assert_eq!(names(&result["folder"]["unlisted"]), vec!["new.vhd"]);
    }

    #[test]
    fn reload_command_follows_the_files_on_disk() {
        let mut fx = Fixture::new();
        fx.write("src/sub/added.vhd");
        std::fs::remove_file(fx.root.join("src/sub/deep/leaf.vhd")).unwrap();
        std::fs::write(
            fx.root.join("src/top.vhd"),
            "entity changed is\nend entity;\n",
        )
        .unwrap();

        fx.mock.expect_message_contains("Loaded workspace root");
        let result = fx.run(RELOAD_PROJECT, vec![]);
        assert_eq!(result["command"], RELOAD_PROJECT);
        assert_eq!(result["files"], 3);
        assert_eq!(text(&result), "Reloaded the project: 3 files are loaded.\n");

        let file = &fx.explain("src/sub/added.vhd")["file"];
        assert_eq!(file["status"], "analyzed");
        assert_eq!(file["loaded"], true);
        assert_eq!(file["stale"], json!([]));
        let file = &fx.explain("src/sub/deep/leaf.vhd")["file"];
        assert_eq!(file["status"], "missing");
        assert_eq!(file["loaded"], false);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity changed is");
    }

    #[test]
    fn file_removed_after_the_project_was_loaded() {
        let mut fx = Fixture::new();
        std::fs::remove_file(fx.root.join("src/sub/deep/leaf.vhd")).unwrap();

        let result = fx.explain("src/sub/deep/leaf.vhd");
        let file = &result["file"];
        assert_eq!(file["status"], "missing");
        assert_eq!(file["loaded"], true);
        assert!(file["stale"][0]
            .as_str()
            .unwrap()
            .contains("still analyzes this file, although it is now missing"));
    }

    #[test]
    fn opened_file_outside_of_the_project() {
        let mut fx = Fixture::new();
        fx.mock
            .expect_warning_contains("is not part of the project");
        fx.open("doc/notes.vhd", "entity notes is\nend entity;\n");

        let result = fx.explain("doc/notes.vhd");
        let file = &result["file"];
        assert_eq!(file["status"], "unlisted");
        assert_eq!(file["loaded"], true);
        assert_eq!(file["non_project"], true);
        assert_eq!(file["loaded_libraries"], json!(["work"]));
        assert_eq!(file["stale"], json!([]));
        assert!(text(&result).contains("as a file outside of the project"));

        let result = fx.run(LIST_ANALYZED_FILES, vec![]);
        assert!(text(&result).contains("library 'work' (opened files outside of the project)"));
        let notes = &result["files"][0];
        assert_eq!(names(&json!([notes])), vec!["notes.vhd"]);
        assert_eq!(notes["non_project"], true);
    }

    #[test]
    fn server_without_configuration_file() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        mock.expect_error_contains("missing vhdl_ls.toml");
        mock.expect_warning_contains("Without library mapping");
        initialize_server(&mut server, root_uri.clone());
        let file = write_file(&root_uri, "a.vhd", "");
        let params = ExecuteCommandParams {
            command: EXPLAIN_PATH.to_owned(),
            arguments: vec![json!(file.as_str())],
            work_done_progress_params: Default::default(),
        };
        let result = server.execute_command(&params).unwrap();
        assert_eq!(result["config_changed"], false);
        assert_eq!(result["file"]["status"], "unlisted");
        assert_eq!(result["file"]["loaded"], false);
    }
}
