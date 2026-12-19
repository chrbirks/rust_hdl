use crate::vhdl_server::{
    same_contents, srcpos_to_location, to_symbol_kind, uri_to_file_name, NonProjectFileHandling,
    VHDLServer,
};
use fnv::FnvHashSet;
use fuzzy_matcher::FuzzyMatcher;
use lsp_types::{
    CreateFilesParams, DeleteFilesParams, DidChangeWatchedFilesParams, OneOf, RenameFilesParams,
    Url, WorkspaceSymbol, WorkspaceSymbolParams, WorkspaceSymbolResponse,
};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::path::{Path, PathBuf};
use vhdl_lang::ast::Designator;
use vhdl_lang::{EntRef, FileInventory, Message, Source};

impl VHDLServer {
    /// Follow the files on disk.
    /// The events only name the files; what happened is read from the disk,
    /// since clients report the same change in different ways.
    pub fn workspace_did_change_watched_files(&mut self, params: &DidChangeWatchedFilesParams) {
        let file_names: FnvHashSet<PathBuf> = params
            .changes
            .iter()
            .map(|change| uri_to_file_name(&change.uri))
            .collect();

        if let Some(config_file) = &self.config_file {
            if file_names.contains(config_file) {
                self.message(Message::log(
                    "Configuration file has changed, reloading project...",
                ));
                return self.reload_project();
            }
        }

        let mut changed = false;
        // The files that a reload would load, if a file is seen that is not loaded
        let mut included = None;
        for file_name in file_names {
            let Some(source) = self.project.get_source(&file_name) else {
                let included = included.get_or_insert_with(|| self.files_of_config_on_disk());
                if file_name.is_file() && included.status_of(&file_name, &[]).status.is_analyzed() {
                    self.message(Message::log("Found new files, reloading project..."));
                    return self.reload_project();
                }
                continue;
            };
            if self.open_documents.contains(source.file_name()) {
                continue;
            }
            match Source::from_latin1_file(source.file_name()) {
                Ok(on_disk) if same_contents(&on_disk, &source) => continue,
                Ok(on_disk) => self.project.update_source(&on_disk),
                Err(_) => self
                    .project
                    .retain_sources(|file_name| file_name != source.file_name()),
            }
            changed = true;
        }
        if changed {
            self.semantic_token_cache.clear();
            self.publish_diagnostics();
        }
    }

    fn files_of_config_on_disk(&self) -> FileInventory {
        let root = self.config_file.as_deref().and_then(Path::parent);
        FileInventory::from_config(&self.read_config_quietly(), root)
    }

    pub fn workspace_symbol(
        &self,
        params: &WorkspaceSymbolParams,
    ) -> Option<WorkspaceSymbolResponse> {
        let trunc_limit = 200;
        let query = params.query.clone();
        let symbols = self
            .project
            .public_symbols()
            .filter_map(|ent| match ent.designator() {
                Designator::Identifier(_) | Designator::Character(_) => {
                    Some((ent, ent.designator().to_string()))
                }
                Designator::OperatorSymbol(op) => Some((ent, op.to_string())),
                Designator::Anonymous(_) => None,
            });

        Some(WorkspaceSymbolResponse::Nested(
            self.filter_workspace_symbols(symbols.into_iter(), &query, trunc_limit),
        ))
    }

    /// Filters found workspace symbols according to a given query.
    /// This uses a fuzzy matcher internally to improve the results.
    /// Queries 'close' to the target string will score high and be included in the
    /// returned vec, while queries 'not close' to the target string will be omitted.
    /// The returned vec is sorted according to the score of the fuzzy matcher.
    fn filter_workspace_symbols<'a>(
        &self,
        symbols: impl Iterator<Item = (EntRef<'a>, String)>,
        query: &str,
        trunc_limit: usize,
    ) -> Vec<WorkspaceSymbol> {
        #[derive(Eq, PartialEq)]
        struct WorkspaceSymbolWithScore {
            symbol: WorkspaceSymbol,
            score: i64,
        }

        impl PartialOrd<Self> for WorkspaceSymbolWithScore {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        impl Ord for WorkspaceSymbolWithScore {
            fn cmp(&self, other: &Self) -> Ordering {
                self.score.cmp(&other.score)
            }
        }

        let symbols_with_scores: BinaryHeap<_> = symbols
            .into_iter()
            .filter_map(|(ent, name)| {
                let decl_pos = ent.decl_pos()?;
                self.string_matcher.fuzzy_match(&name, query).map(|score| {
                    WorkspaceSymbolWithScore {
                        symbol: WorkspaceSymbol {
                            name: ent.describe(),
                            kind: to_symbol_kind(ent.kind()),
                            tags: None,
                            container_name: ent.parent.map(|ent| ent.path_name()),
                            location: OneOf::Left(srcpos_to_location(decl_pos)),
                            data: None,
                        },
                        score,
                    }
                })
            })
            .take(trunc_limit)
            .collect();
        symbols_with_scores
            .into_sorted_vec()
            .into_iter()
            .rev()
            .map(|wsws| wsws.symbol)
            .collect()
    }

    /// Load the configuration and the files again.
    /// Files are read from disk, except those that the editor has open.
    pub(crate) fn reload_project(&mut self) {
        let config = self.load_config();
        self.severity_map = *config.severities();
        self.case_transform = config.preferred_case();

        let open_documents = &self.open_documents;
        self.project
            .retain_sources(|file_name| open_documents.contains(file_name));
        self.project
            .update_config(config, &mut self.message_filter());
        self.restore_open_non_project_files();
        self.semantic_token_cache.clear();
        self.publish_diagnostics();
    }

    /// Open files that the configuration does not list are left without a library
    fn restore_open_non_project_files(&mut self) {
        let unmapped: Vec<Source> = self
            .open_documents
            .iter()
            .filter_map(|file_name| self.project.get_source(file_name))
            .filter(|source| self.project.library_mapping_of(source).is_empty())
            .collect();
        for source in unmapped {
            self.project
                .retain_sources(|file_name| file_name != source.file_name());
            match self.settings.non_project_file_handling {
                NonProjectFileHandling::Analyze => self.project.update_source(&source),
                NonProjectFileHandling::Ignore => {
                    self.open_documents.remove(source.file_name());
                }
            }
        }
    }

    /// The editor no longer has these files open under their old names
    fn forget_open_documents<'a>(&mut self, uris: impl Iterator<Item = &'a str>) {
        for uri in uris {
            let source = Url::parse(uri)
                .ok()
                .and_then(|uri| self.project.get_source(&uri_to_file_name(&uri)));
            if let Some(source) = source {
                self.open_documents.remove(source.file_name());
            }
        }
    }

    pub fn workspace_did_create_files(&mut self, params: &CreateFilesParams) {
        self.message(Message::log(format!(
            "Created file {:?}, reloading project",
            params.files
        )));

        self.reload_project();
    }

    pub fn workspace_did_rename_files(&mut self, params: &RenameFilesParams) {
        self.message(Message::log(format!(
            "Renamed files: {:?}, reloading project",
            params.files
        )));

        self.forget_open_documents(params.files.iter().map(|file| file.old_uri.as_str()));
        self.reload_project();
    }

    pub fn workspace_did_delete_files(&mut self, params: &DeleteFilesParams) {
        self.message(Message::log(format!(
            "Deleted files: {:?}, reloading project",
            params.files
        )));

        self.forget_open_documents(params.files.iter().map(|file| file.uri.as_str()));
        self.reload_project();
    }
}

#[cfg(test)]
mod tests {
    use crate::vhdl_server::file_report::tests::Fixture;
    use lsp_types::{
        DeleteFilesParams, DidChangeWatchedFilesParams, FileChangeType, FileDelete, FileEvent,
        FileRename, PublishDiagnosticsParams, RenameFilesParams,
    };
    use serde_json::json;

    const NOTES: &str = "entity notes is\nend entity;\n";
    const EDITED: &str = "entity edited is\nend entity;\n";
    const EDITED_NOTES: &str = "entity my_notes is\nend entity;\n";
    const BROKEN: &str = "entity broken is\nend entity other;\n";

    /// Expects the messages of a reload; expectations on diagnostics follow
    fn expect_reload(fx: &Fixture) {
        fx.mock.expect_message_contains("Loaded workspace root");
    }

    fn reload(fx: &mut Fixture) {
        fx.server.reload_project();
    }

    fn expect_diagnostic(fx: &Fixture, message: &str) {
        fx.mock
            .expect_notification_contains("textDocument/publishDiagnostics", message);
    }

    fn expect_no_diagnostics(fx: &Fixture, file: &str) {
        fx.mock.expect_notification(
            "textDocument/publishDiagnostics",
            PublishDiagnosticsParams {
                uri: fx.uri(file),
                diagnostics: vec![],
                version: None,
            },
        );
    }

    fn write(fx: &Fixture, file: &str, contents: &str) {
        std::fs::write(fx.root.join(file), contents).unwrap();
    }

    fn remove(fx: &Fixture, file: &str) {
        std::fs::remove_file(fx.root.join(file)).unwrap();
    }

    /// The client reports events for the files
    fn watched(fx: &mut Fixture, typ: FileChangeType, files: &[&str]) {
        let changes = files
            .iter()
            .map(|file| FileEvent::new(fx.uri(file), typ))
            .collect();
        fx.server
            .workspace_did_change_watched_files(&DidChangeWatchedFilesParams { changes });
    }

    fn is_loaded(fx: &mut Fixture, file: &str) -> bool {
        fx.explain(file)["file"]["loaded"] == true
    }

    #[test]
    fn reload_reads_files_from_disk() {
        let mut fx = Fixture::new();
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity top is");

        write(&fx, "src/top.vhd", BROKEN);
        expect_reload(&fx);
        expect_diagnostic(&fx, "End identifier mismatch");
        reload(&mut fx);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity broken is");

        fx.write("src/top.vhd");
        expect_reload(&fx);
        expect_no_diagnostics(&fx, "src/top.vhd");
        reload(&mut fx);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity top is");
    }

    #[test]
    fn reload_keeps_the_text_of_open_files() {
        let mut fx = Fixture::new();
        fx.open("src/top.vhd", EDITED);
        write(&fx, "src/top.vhd", BROKEN);
        write(&fx, "tb/tb_top.vhd", NOTES);

        expect_reload(&fx);
        reload(&mut fx);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity edited is");
        assert_eq!(fx.first_line("tb/tb_top.vhd").unwrap(), "entity notes is");
        assert_eq!(
            fx.explain("src/top.vhd")["file"]["loaded_libraries"],
            json!(["lib"])
        );
    }

    #[test]
    fn reload_loads_new_files_and_drops_removed_files() {
        let mut fx = Fixture::new();
        write(&fx, "src/sub/deep/leaf.vhd", BROKEN);
        expect_reload(&fx);
        expect_diagnostic(&fx, "End identifier mismatch");
        reload(&mut fx);

        fx.write("src/sub/added.vhd");
        remove(&fx, "src/sub/deep/leaf.vhd");
        expect_reload(&fx);
        expect_no_diagnostics(&fx, "src/sub/deep/leaf.vhd");
        reload(&mut fx);

        assert!(is_loaded(&mut fx, "src/sub/added.vhd"));
        assert!(!is_loaded(&mut fx, "src/sub/deep/leaf.vhd"));
        assert!(fx.first_line("src/sub/deep/leaf.vhd").is_none());
    }

    #[test]
    fn opened_file_outside_of_the_project_survives_a_reload() {
        let mut fx = Fixture::new();
        fx.mock
            .expect_warning_contains("is not part of the project");
        fx.open("doc/notes.vhd", NOTES);

        expect_reload(&fx);
        reload(&mut fx);

        let file = &fx.explain("doc/notes.vhd")["file"];
        assert_eq!(file["loaded_libraries"], json!(["work"]));
    }

    #[test]
    fn closing_a_file_restores_the_contents_on_disk() {
        let mut fx = Fixture::new();
        expect_diagnostic(&fx, "End identifier mismatch");
        fx.open("src/top.vhd", BROKEN);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity broken is");

        expect_no_diagnostics(&fx, "src/top.vhd");
        fx.close("src/top.vhd");
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity top is");

        // Closed files follow the disk again
        write(&fx, "src/top.vhd", EDITED);
        expect_reload(&fx);
        // Files that had diagnostics are published again without any
        expect_no_diagnostics(&fx, "src/top.vhd");
        reload(&mut fx);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity edited is");
    }

    #[test]
    fn closing_a_file_outside_of_the_project_drops_it() {
        let mut fx = Fixture::new();
        fx.mock
            .expect_warning_contains("is not part of the project");
        expect_diagnostic(&fx, "End identifier mismatch");
        fx.open("doc/notes.vhd", BROKEN);
        assert!(is_loaded(&mut fx, "doc/notes.vhd"));

        expect_no_diagnostics(&fx, "doc/notes.vhd");
        fx.close("doc/notes.vhd");
        assert!(!is_loaded(&mut fx, "doc/notes.vhd"));
    }

    #[test]
    fn closing_a_file_that_was_removed_drops_it() {
        let mut fx = Fixture::new();
        fx.open("src/top.vhd", EDITED);
        remove(&fx, "src/top.vhd");

        fx.mock.expect_message_contains("Loaded workspace root");
        fx.close("src/top.vhd");
        assert!(!is_loaded(&mut fx, "src/top.vhd"));
    }

    #[test]
    fn renamed_and_deleted_files_are_no_longer_open() {
        let mut fx = Fixture::new();
        fx.open("src/top.vhd", EDITED);
        fx.open("src/sub/deep/leaf.vhd", NOTES);
        std::fs::rename(fx.root.join("src/top.vhd"), fx.root.join("src/moved.vhd")).unwrap();
        remove(&fx, "src/sub/deep/leaf.vhd");

        fx.mock.expect_message_contains("Renamed files");
        fx.mock.expect_message_contains("Loaded workspace root");
        fx.server.workspace_did_rename_files(&RenameFilesParams {
            files: vec![FileRename {
                old_uri: fx.uri("src/top.vhd").to_string(),
                new_uri: fx.uri("src/moved.vhd").to_string(),
            }],
        });
        assert!(!is_loaded(&mut fx, "src/top.vhd"));
        assert_eq!(fx.first_line("src/moved.vhd").unwrap(), "entity top is");

        fx.mock.expect_message_contains("Deleted files");
        fx.mock.expect_message_contains("Loaded workspace root");
        fx.server.workspace_did_delete_files(&DeleteFilesParams {
            files: vec![FileDelete {
                uri: fx.uri("src/sub/deep/leaf.vhd").to_string(),
            }],
        });
        assert!(!is_loaded(&mut fx, "src/sub/deep/leaf.vhd"));
    }

    #[test]
    fn files_changed_on_disk_are_read_again() {
        let mut fx = Fixture::new();
        write(&fx, "src/top.vhd", BROKEN);
        expect_diagnostic(&fx, "End identifier mismatch");
        watched(&mut fx, FileChangeType::CHANGED, &["src/top.vhd"]);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity broken is");

        fx.write("src/top.vhd");
        expect_no_diagnostics(&fx, "src/top.vhd");
        // What happened is read from the disk, not from the kind of event
        watched(&mut fx, FileChangeType::CREATED, &["src/top.vhd"]);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity top is");
    }

    #[test]
    fn events_for_unchanged_files_are_ignored() {
        let mut fx = Fixture::new();
        watched(
            &mut fx,
            FileChangeType::CHANGED,
            &["src/top.vhd", "tb/tb_top.vhd", "doc/notes.vhd"],
        );
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity top is");
    }

    #[test]
    fn open_files_do_not_follow_the_disk() {
        let mut fx = Fixture::new();
        fx.open("src/top.vhd", EDITED);
        fx.mock
            .expect_warning_contains("is not part of the project");
        fx.open("doc/notes.vhd", EDITED_NOTES);

        write(&fx, "src/top.vhd", BROKEN);
        write(&fx, "doc/notes.vhd", BROKEN);
        watched(
            &mut fx,
            FileChangeType::CHANGED,
            &["src/top.vhd", "doc/notes.vhd"],
        );
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity edited is");
        assert_eq!(
            fx.first_line("doc/notes.vhd").unwrap(),
            "entity my_notes is"
        );

        // Not even when the file is removed
        remove(&fx, "src/top.vhd");
        watched(&mut fx, FileChangeType::DELETED, &["src/top.vhd"]);
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity edited is");
    }

    #[test]
    fn new_files_are_loaded_if_a_library_includes_them() {
        let mut fx = Fixture::new();
        fx.write("src/sub/added.vhd");
        fx.write("tb/sub/tb_added.vhd");
        fx.write("src/old/legacy3.vhd");
        fx.write("doc/more.vhd");

        // Not matched by a pattern, or excluded
        watched(
            &mut fx,
            FileChangeType::CREATED,
            &["tb/sub/tb_added.vhd", "src/old/legacy3.vhd", "doc/more.vhd"],
        );
        assert!(!is_loaded(&mut fx, "src/sub/added.vhd"));

        fx.mock.expect_message_contains("Found new files");
        expect_reload(&fx);
        watched(&mut fx, FileChangeType::CREATED, &["src/sub/added.vhd"]);
        assert!(is_loaded(&mut fx, "src/sub/added.vhd"));
        assert!(!is_loaded(&mut fx, "tb/sub/tb_added.vhd"));
        assert!(!is_loaded(&mut fx, "src/old/legacy3.vhd"));
        assert!(!is_loaded(&mut fx, "doc/more.vhd"));
        assert_eq!(
            fx.explain("src/sub/added.vhd")["file"]["loaded_libraries"],
            json!(["lib"])
        );
    }

    #[test]
    fn an_event_for_a_new_file_that_is_already_gone_is_ignored() {
        let mut fx = Fixture::new();
        watched(&mut fx, FileChangeType::CREATED, &["src/sub/added.vhd"]);
        assert!(!is_loaded(&mut fx, "src/sub/added.vhd"));
    }

    #[test]
    fn removed_files_are_dropped() {
        let mut fx = Fixture::new();
        write(&fx, "src/sub/deep/leaf.vhd", BROKEN);
        expect_diagnostic(&fx, "End identifier mismatch");
        watched(&mut fx, FileChangeType::CHANGED, &["src/sub/deep/leaf.vhd"]);

        remove(&fx, "src/sub/deep/leaf.vhd");
        expect_no_diagnostics(&fx, "src/sub/deep/leaf.vhd");
        watched(&mut fx, FileChangeType::DELETED, &["src/sub/deep/leaf.vhd"]);
        assert!(!is_loaded(&mut fx, "src/sub/deep/leaf.vhd"));
        assert!(is_loaded(&mut fx, "src/top.vhd"));
    }

    #[test]
    fn a_batch_of_events_reloads_once() {
        let mut fx = Fixture::new();
        fx.write("src/sub/added.vhd");
        fx.write("src/sub/added2.vhd");
        write(&fx, "src/top.vhd", EDITED);
        remove(&fx, "src/sub/deep/leaf.vhd");
        std::fs::write(
            fx.root.join("vhdl_ls.toml"),
            "[libraries]\nother.files = ['src/**/*.vhd']\n",
        )
        .unwrap();

        fx.mock
            .expect_message_contains("Configuration file has changed");
        expect_reload(&fx);
        watched(
            &mut fx,
            FileChangeType::CHANGED,
            &[
                "src/sub/added.vhd",
                "src/top.vhd",
                "vhdl_ls.toml",
                "src/sub/added2.vhd",
                "src/sub/deep/leaf.vhd",
            ],
        );
        assert_eq!(fx.first_line("src/top.vhd").unwrap(), "entity edited is");
        assert_eq!(
            fx.explain("src/sub/added2.vhd")["file"]["loaded_libraries"],
            json!(["other"])
        );
        assert!(!is_loaded(&mut fx, "src/sub/deep/leaf.vhd"));
        assert!(!is_loaded(&mut fx, "tb/tb_top.vhd"));
    }
}
