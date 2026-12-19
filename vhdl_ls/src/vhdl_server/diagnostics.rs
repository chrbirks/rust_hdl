use crate::vhdl_server::{file_name_to_uri, to_lsp_range, VHDLServer};
use fnv::FnvHashMap;
use lsp_types::{
    DiagnosticRelatedInformation, DiagnosticSeverity, DiagnosticTag, Location, NumberOrString,
    PublishDiagnosticsParams, Url,
};
use std::collections::hash_map::Entry;
use vhdl_lang::{Diagnostic, ErrorCode, Severity, SeverityMap};

impl VHDLServer {
    pub fn publish_diagnostics(&mut self) {
        let diagnostics = self.project.analyse();

        if self.settings.no_lint {
            return;
        }

        let tag_unnecessary = self.client_supports_unnecessary_tag();
        let supports_related_information = self.client_supports_related_information();
        let diagnostics = {
            if supports_related_information {
                diagnostics
            } else {
                flatten_related(diagnostics)
            }
        };

        let mut by_uri = diagnostics_by_uri(diagnostics);
        for (file_uri, cached_diagnostics) in self.diagnostic_cache.iter_mut() {
            let Some(mut new_diagnostics) = by_uri.remove(file_uri) else {
                // Diagnostics are in the cache, but not in the newly created diagnostics.
                // This means that there are no longer any diagnostics in the given file.
                // As a consequence, the client needs to be updated
                let publish_diagnostics = PublishDiagnosticsParams {
                    uri: file_uri.clone(),
                    diagnostics: vec![],
                    version: None,
                };
                self.rpc
                    .send_notification("textDocument/publishDiagnostics", publish_diagnostics);
                cached_diagnostics.clear();
                continue;
            };
            // Diagnostics are in the cache, but they are not equivalent to the old diagnostics.
            // This means that we need to update the client, i.e., send a notification.
            if &new_diagnostics != cached_diagnostics {
                let lsp_diagnostics = new_diagnostics
                    .iter()
                    .filter_map(|diag| {
                        to_lsp_diagnostic(diag.clone(), &self.severity_map, tag_unnecessary)
                    })
                    .collect();
                let publish_diagnostics = PublishDiagnosticsParams {
                    uri: file_uri.clone(),
                    diagnostics: lsp_diagnostics,
                    version: None,
                };
                self.rpc
                    .send_notification("textDocument/publishDiagnostics", publish_diagnostics);
                cached_diagnostics.clear();
                cached_diagnostics.append(&mut new_diagnostics);
            }
            // else: diagnostics are the same in the cache and the new analysis state.
            // No need to update.
        }

        // These are new diagnostics that weren't in the cache before.
        for (file_uri, diagnostics) in by_uri {
            let lsp_diagnostics = diagnostics
                .iter()
                .filter_map(|diag| {
                    to_lsp_diagnostic(diag.clone(), &self.severity_map, tag_unnecessary)
                })
                .collect();
            let publish_diagnostics = PublishDiagnosticsParams {
                uri: file_uri.clone(),
                diagnostics: lsp_diagnostics,
                version: None,
            };
            self.rpc
                .send_notification("textDocument/publishDiagnostics", publish_diagnostics);
            self.diagnostic_cache.insert(file_uri, diagnostics);
        }
    }
}

fn diagnostics_by_uri(diagnostics: Vec<Diagnostic>) -> FnvHashMap<Url, Vec<Diagnostic>> {
    let mut map: FnvHashMap<Url, Vec<Diagnostic>> = FnvHashMap::default();

    for diagnostic in diagnostics {
        let uri = file_name_to_uri(diagnostic.pos.source.file_name());
        match map.entry(uri) {
            Entry::Occupied(mut entry) => entry.get_mut().push(diagnostic),
            Entry::Vacant(entry) => {
                let vec = vec![diagnostic];
                entry.insert(vec);
            }
        }
    }

    // The order in which diagnostics are found differs from one analysis to the next.
    // Without an order of their own, unchanged diagnostics would be sent again.
    for diagnostics in map.values_mut() {
        diagnostics.sort_by(|a, b| sort_key(a).cmp(&sort_key(b)));
    }

    map
}

fn sort_key(diagnostic: &Diagnostic) -> (vhdl_lang::Position, vhdl_lang::Position, &str, &str) {
    (
        diagnostic.pos.start(),
        diagnostic.pos.end(),
        diagnostic.code.into(),
        &diagnostic.message,
    )
}

fn flatten_related(diagnostics: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut flat_diagnostics = Vec::new();
    for mut diagnostic in diagnostics {
        flat_diagnostics.extend(diagnostic.drain_related());
        flat_diagnostics.push(diagnostic);
    }
    flat_diagnostics
}

fn to_lsp_diagnostic(
    diagnostic: Diagnostic,
    severity_map: &SeverityMap,
    tag_unnecessary: bool,
) -> Option<lsp_types::Diagnostic> {
    let severity = match severity_map[diagnostic.code]? {
        Severity::Error => DiagnosticSeverity::ERROR,
        Severity::Warning => DiagnosticSeverity::WARNING,
        Severity::Info => DiagnosticSeverity::INFORMATION,
        Severity::Hint => DiagnosticSeverity::HINT,
    };

    let related_information = if !diagnostic.related.is_empty() {
        let mut related_information = Vec::new();
        for (pos, msg) in diagnostic.related {
            let uri = file_name_to_uri(pos.source.file_name());
            related_information.push(DiagnosticRelatedInformation {
                location: Location {
                    uri: uri.clone(),
                    range: to_lsp_range(pos.range()),
                },
                message: msg,
            })
        }
        Some(related_information)
    } else {
        None
    };

    // Code that can be removed without changing the design
    let is_unnecessary = matches!(
        diagnostic.code,
        ErrorCode::Unused | ErrorCode::UnnecessaryWorkLibrary
    );

    Some(lsp_types::Diagnostic {
        range: to_lsp_range(diagnostic.pos.range()),
        severity: Some(severity),
        code: Some(NumberOrString::String(format!("{}", diagnostic.code))),
        source: Some("vhdl ls".to_owned()),
        message: diagnostic.message,
        related_information,
        tags: (tag_unnecessary && is_unnecessary).then(|| vec![DiagnosticTag::UNNECESSARY]),
        ..Default::default()
    })
}

#[cfg(test)]
pub mod tests {
    use crate::vhdl_server::tests::{
        expect_loaded_config_messages, initialize_server, setup_server, temp_root_uri,
        write_config, write_file,
    };
    use lsp_types::{
        DiagnosticSeverity, DidChangeTextDocumentParams, NumberOrString, Position,
        PublishDiagnosticsParams, Range, TextDocumentContentChangeEvent,
        VersionedTextDocumentIdentifier,
    };
    use regex::Regex;

    use super::{diagnostics_by_uri, file_name_to_uri, to_lsp_diagnostic, DiagnosticTag};
    use lsp_types::{
        ClientCapabilities, InitializeParams, PublishDiagnosticsClientCapabilities, TagSupport,
        TextDocumentClientCapabilities,
    };
    use std::path::Path;
    use vhdl_lang::{Diagnostic, ErrorCode, SeverityMap, Source};

    fn tags_of(code: ErrorCode, tag_unnecessary: bool) -> Option<Vec<DiagnosticTag>> {
        let source = Source::inline(Path::new("file.vhd"), "signal unused : bit;");
        let pos = source.pos(
            vhdl_lang::Position::new(0, 7),
            vhdl_lang::Position::new(0, 13),
        );
        let diagnostic = Diagnostic::new(pos, "message", code);
        to_lsp_diagnostic(diagnostic, &SeverityMap::default(), tag_unnecessary)
            .unwrap()
            .tags
    }

    #[test]
    fn code_that_can_be_removed_is_tagged_as_unnecessary() {
        let unnecessary = Some(vec![DiagnosticTag::UNNECESSARY]);
        assert_eq!(tags_of(ErrorCode::Unused, true), unnecessary);
        assert_eq!(
            tags_of(ErrorCode::UnnecessaryWorkLibrary, true),
            unnecessary
        );
        assert_eq!(tags_of(ErrorCode::NeverRead, true), None);
        assert_eq!(tags_of(ErrorCode::Unresolved, true), None);
        // The client does not render the tag
        assert_eq!(tags_of(ErrorCode::Unused, false), None);
    }

    #[test]
    fn diagnostics_of_a_file_are_ordered_by_position() {
        let file_name = std::env::temp_dir().join("file.vhd");
        let source = Source::inline(&file_name, "one\ntwo\nthree\n");
        let diagnostic = |line: u32, message: &str, code: ErrorCode| {
            Diagnostic::new(
                source.pos(
                    vhdl_lang::Position::new(line, 0),
                    vhdl_lang::Position::new(line, 3),
                ),
                message,
                code,
            )
        };
        let ordered = vec![
            diagnostic(0, "b", ErrorCode::Unused),
            diagnostic(1, "a", ErrorCode::NeverRead),
            diagnostic(1, "a", ErrorCode::Unused),
            diagnostic(1, "b", ErrorCode::Unused),
            diagnostic(2, "a", ErrorCode::Unused),
        ];
        let uri = file_name_to_uri(&file_name);

        let mut reversed = ordered.clone();
        reversed.reverse();
        assert_eq!(diagnostics_by_uri(reversed)[&uri], ordered);

        let mut rotated = ordered.clone();
        rotated.rotate_left(2);
        assert_eq!(diagnostics_by_uri(rotated)[&uri], ordered);
    }

    #[test]
    fn tags_depend_on_the_client() {
        let client = |tags: Option<Vec<DiagnosticTag>>| {
            let (mock, mut server) = setup_server();
            let (_tempdir, root_uri) = temp_root_uri();
            mock.expect_error_contains("missing vhdl_ls.toml");
            mock.expect_warning_contains("Without library mapping");
            #[allow(deprecated)]
            server.initialize_request(InitializeParams {
                root_uri: Some(root_uri),
                capabilities: ClientCapabilities {
                    text_document: Some(TextDocumentClientCapabilities {
                        publish_diagnostics: Some(PublishDiagnosticsClientCapabilities {
                            tag_support: tags.map(|value_set| TagSupport { value_set }),
                            ..Default::default()
                        }),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                ..Default::default()
            });
            server.client_supports_unnecessary_tag()
        };
        assert!(client(Some(vec![
            DiagnosticTag::UNNECESSARY,
            DiagnosticTag::DEPRECATED
        ])));
        assert!(!client(Some(vec![DiagnosticTag::DEPRECATED])));
        assert!(!client(None));
    }

    #[test]
    fn only_send_diagnostics_once() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        write_file(
            &root_uri,
            "file1.vhd",
            "\
architecture rtl of ent1 is
begin
end;
",
        );
        let file2_uri = write_file(
            &root_uri,
            "file2.vhd",
            "\
architecture rtl of ent2 is
begin
end;
",
        );
        let config_uri = write_config(
            &root_uri,
            "
[libraries]
lib.files = [
  'file1.vhd',
  'file2.vhd'
]
",
        );

        let publish_diagnostics3 = PublishDiagnosticsParams {
            uri: file2_uri.clone(),
            diagnostics: vec![lsp_types::Diagnostic {
                range: Range::new(
                    Position::new(0, "architecture rtl of ".len() as u32),
                    Position::new(0, "architecture rtl of ent3".len() as u32),
                ),
                code: Some(NumberOrString::String("unresolved".to_owned())),
                severity: Some(DiagnosticSeverity::ERROR),
                source: Some("vhdl ls".to_owned()),
                message: "No primary unit \'ent3\' within library \'lib\'".to_owned(),
                ..Default::default()
            }],
            version: None,
        };

        expect_loaded_config_messages(&mock, &config_uri);
        // Initially, we get two reports for both files.
        mock.expect_notification_contains_regex(
            "textDocument/publishDiagnostics",
            Regex::new(r#"No primary unit 'ent\d' within library 'lib'"#).unwrap(),
        );
        mock.expect_notification_contains_regex(
            "textDocument/publishDiagnostics",
            Regex::new(r#"No primary unit 'ent\d' within library 'lib'"#).unwrap(),
        );
        // Only expect one new notification after changing file2
        mock.expect_notification("textDocument/publishDiagnostics", publish_diagnostics3);

        initialize_server(&mut server, root_uri.clone());

        // Change "ent2" to "ent3"
        server.text_document_did_change_notification(&DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier::new(file2_uri, 0),
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(
                    Position::new(0, "architecture rtl of ent".len() as u32),
                    Position::new(0, "architecture rtl of ent2".len() as u32),
                )),
                range_length: None,
                text: "3".to_string(),
            }],
        })
    }

    /// The texts in between are not analysed: the last one equals the first one
    #[test]
    fn changes_that_arrive_together_are_analysed_once() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        let file_uri = write_file(
            &root_uri,
            "file.vhd",
            "\
entity ent is
end entity;
",
        );
        let config_uri = write_config(
            &root_uri,
            "
[libraries]
lib.files = ['file.vhd']
",
        );
        expect_loaded_config_messages(&mock, &config_uri);
        initialize_server(&mut server, root_uri.clone());

        let change = |version, start: usize, end: usize, text: &str| DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier::new(file_uri.clone(), version),
            content_changes: vec![TextDocumentContentChangeEvent {
                range: Some(Range::new(
                    Position::new(0, start as u32),
                    Position::new(0, end as u32),
                )),
                range_length: None,
                text: text.to_string(),
            }],
        };
        server.text_documents_did_change(&[
            change(1, "entity ent ".len(), "entity ent is".len(), ""),
            change(2, "entity ent ".len(), "entity ent ".len(), "is"),
        ]);
    }
}
