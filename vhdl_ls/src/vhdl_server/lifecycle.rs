use crate::vhdl_server::semantic_tokens::{TOKEN_MODIFIERS, TOKEN_TYPES};
use crate::vhdl_server::{NonProjectFileHandling, VHDLServer};
use lsp_types::*;
use serde_json::Value;
use vhdl_lang::{Message, Project};

/// The files that the client is asked to watch
pub(crate) const WATCHED_FILES: [&str; 3] = ["**/vhdl_ls.toml", "**/*.vhd", "**/*.vhdl"];

impl VHDLServer {
    fn apply_initial_options(&mut self, options: &Value) {
        let Some(non_project_file_handling) = options.get("nonProjectFiles") else {
            return;
        };
        match non_project_file_handling {
            Value::String(handling) => match NonProjectFileHandling::from_string(handling) {
                None => self.message(Message::error(format!(
                    "Illegal setting {handling} for nonProjectFiles setting"
                ))),
                Some(handling) => self.settings.non_project_file_handling = handling,
            },
            _ => self.message(Message::error("nonProjectFiles must be a string")),
        }
    }

    /// Register capabilities on the client side:
    /// - watch the workspace config file and VHDL files for changes
    fn register_capabilities(&mut self) {
        if self.client_supports_did_change_watched_files() {
            let register_options = DidChangeWatchedFilesRegistrationOptions {
                watchers: WATCHED_FILES
                    .iter()
                    .map(|pattern| FileSystemWatcher {
                        glob_pattern: GlobPattern::String((*pattern).to_owned()),
                        kind: None,
                    })
                    .collect(),
            };
            let params = RegistrationParams {
                registrations: vec![Registration {
                    id: "workspace/didChangeWatchedFiles".to_owned(),
                    method: "workspace/didChangeWatchedFiles".to_owned(),
                    register_options: serde_json::to_value(register_options).ok(),
                }],
            };
            self.rpc.send_request("client/registerCapability", params);
        }
    }

    pub fn initialized_notification(&mut self) {
        self.register_capabilities();
        self.publish_diagnostics();
    }

    pub fn initialize_request(&mut self, init_params: InitializeParams) -> InitializeResult {
        self.config_file = self.root_uri_config_file(&init_params);
        let config = self.load_config();
        self.case_transform = config.preferred_case();
        self.severity_map = *config.severities();
        self.project = Project::from_config(config, &mut self.message_filter());
        self.project.enable_all_linters();
        if let Some(options) = &init_params.initialization_options {
            self.apply_initial_options(options)
        }
        self.init_params = Some(init_params);
        let trigger_chars: Vec<String> = r"'.".chars().map(|ch| ch.to_string()).collect();

        let file_ops = Some(FileOperationRegistrationOptions {
            filters: vec![FileOperationFilter {
                pattern: FileOperationPattern {
                    glob: "**/*.{vhd,vhdl}".into(),
                    ..Default::default()
                },
                ..Default::default()
            }],
        });

        let capabilities = ServerCapabilities {
            text_document_sync: Some(TextDocumentSyncCapability::Options(
                TextDocumentSyncOptions {
                    open_close: Some(true),
                    change: Some(TextDocumentSyncKind::INCREMENTAL),
                    ..Default::default()
                },
            )),
            declaration_provider: Some(DeclarationCapability::Simple(true)),
            definition_provider: Some(OneOf::Left(true)),
            type_definition_provider: Some(TypeDefinitionProviderCapability::Simple(true)),
            hover_provider: Some(HoverProviderCapability::Simple(true)),
            references_provider: Some(OneOf::Left(true)),
            implementation_provider: Some(ImplementationProviderCapability::Simple(true)),
            rename_provider: Some(OneOf::Right(RenameOptions {
                prepare_provider: Some(true),
                work_done_progress_options: Default::default(),
            })),
            workspace_symbol_provider: Some(OneOf::Left(true)),
            document_symbol_provider: Some(OneOf::Left(true)),
            document_highlight_provider: Some(OneOf::Left(true)),
            semantic_tokens_provider: Some(
                SemanticTokensServerCapabilities::SemanticTokensOptions(SemanticTokensOptions {
                    legend: SemanticTokensLegend {
                        token_types: TOKEN_TYPES.to_vec(),
                        token_modifiers: TOKEN_MODIFIERS.to_vec(),
                    },
                    full: Some(SemanticTokensFullOptions::Bool(true)),
                    range: Some(true),
                    work_done_progress_options: Default::default(),
                }),
            ),
            completion_provider: Some(CompletionOptions {
                resolve_provider: Some(true),
                trigger_characters: Some(trigger_chars),
                completion_item: Some(CompletionOptionsCompletionItem {
                    label_details_support: Some(true),
                }),
                ..Default::default()
            }),
            signature_help_provider: Some(SignatureHelpOptions {
                trigger_characters: Some(
                    crate::vhdl_server::signature_help::TRIGGER_CHARACTERS
                        .map(str::to_owned)
                        .to_vec(),
                ),
                retrigger_characters: None,
                work_done_progress_options: Default::default(),
            }),
            execute_command_provider: Some(ExecuteCommandOptions {
                commands: crate::vhdl_server::file_report::COMMANDS
                    .map(str::to_owned)
                    .to_vec(),
                work_done_progress_options: Default::default(),
            }),
            workspace: Some(WorkspaceServerCapabilities {
                file_operations: Some(WorkspaceFileOperationsServerCapabilities {
                    did_create: file_ops.clone(),
                    did_rename: file_ops.clone(),
                    did_delete: file_ops.clone(),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };

        InitializeResult {
            capabilities,
            server_info: Some(ServerInfo {
                name: env!("CARGO_PKG_NAME").to_owned(),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            }),
        }
    }

    pub fn shutdown_server(&mut self) {
        self.init_params = None;
    }

    pub fn exit_notification(&mut self) {
        match self.init_params {
            Some(_) => ::std::process::exit(1),
            None => ::std::process::exit(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::vhdl_server::tests::{setup_server, temp_root_uri};
    use lsp_types::InitializeParams;

    #[test]
    fn server_reports_its_name_and_version() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        mock.expect_error_contains("missing vhdl_ls.toml");
        mock.expect_warning_contains("Without library mapping");
        #[allow(deprecated)]
        let result = server.initialize_request(InitializeParams {
            root_uri: Some(root_uri),
            ..Default::default()
        });
        let info = result.server_info.unwrap();
        assert_eq!(info.name, "vhdl_ls");
        assert_eq!(info.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    }

    #[test]
    fn server_offers_signature_help() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        mock.expect_error_contains("missing vhdl_ls.toml");
        mock.expect_warning_contains("Without library mapping");
        #[allow(deprecated)]
        let result = server.initialize_request(InitializeParams {
            root_uri: Some(root_uri),
            ..Default::default()
        });
        let options = result.capabilities.signature_help_provider.unwrap();
        assert_eq!(
            options.trigger_characters,
            Some(vec!["(".to_owned(), ",".to_owned()])
        );
    }
}
