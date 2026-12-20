use crate::vhdl_server::{
    from_lsp_pos, from_lsp_range, same_contents, srcpos_to_location, to_lsp_range,
    uri_to_file_name, NonProjectFileHandling, VHDLServer,
};
use lsp_types::{
    DidChangeTextDocumentParams, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DocumentHighlight, DocumentHighlightKind, GotoDefinitionResponse, Hover, HoverContents,
    LanguageString, Location, MarkedString, ReferenceParams, TextDocumentItem,
    TextDocumentPositionParams,
};
use vhdl_lang::{Message, Source};

/// The most lines of the type tree shown in a hover
const HOVER_TREE_LINES: usize = 40;

impl VHDLServer {
    pub fn text_document_did_open_notification(&mut self, params: &DidOpenTextDocumentParams) {
        let TextDocumentItem { uri, text, .. } = &params.text_document;
        let file_name = uri_to_file_name(uri);
        if let Some(source) = self.project.get_source(&file_name) {
            source.change(None, text);
            self.project.update_source(&source);
            self.open_documents.insert(source.file_name().to_owned());
            // Clear all cached semantic tokens: cross-file references mean a
            // change in one file can affect resolved entities in other files.
            self.semantic_token_cache.clear();
            self.publish_diagnostics();
        } else {
            match self.settings.non_project_file_handling {
                NonProjectFileHandling::Ignore => {}
                NonProjectFileHandling::Analyze => {
                    self.message(Message::warning(format!(
                        "Opening file {} that is not part of the project",
                        file_name.to_string_lossy()
                    )));
                    let source = Source::inline(&file_name, text);
                    self.project.update_source(&source);
                    self.open_documents.insert(source.file_name().to_owned());
                    self.semantic_token_cache.clear();
                    self.publish_diagnostics();
                }
            }
        }
    }

    /// The editor no longer holds the file, so that the file on disk applies again
    pub fn text_document_did_close_notification(&mut self, params: &DidCloseTextDocumentParams) {
        let file_name = uri_to_file_name(&params.text_document.uri);
        let Some(source) = self.project.get_source(&file_name) else {
            return;
        };
        if !self.open_documents.remove(source.file_name()) {
            return;
        }
        if self.is_non_project_file(&source) {
            self.project
                .retain_sources(|file_name| file_name != source.file_name());
        } else {
            match Source::from_latin1_file(source.file_name()) {
                Ok(on_disk) if same_contents(&on_disk, &source) => return,
                Ok(on_disk) => self.project.update_source(&on_disk),
                // The file is gone
                Err(_) => return self.reload_project(),
            }
        }
        self.semantic_token_cache.clear();
        self.publish_diagnostics();
    }

    pub fn text_document_did_change_notification(&mut self, params: &DidChangeTextDocumentParams) {
        self.text_documents_did_change(std::slice::from_ref(params));
    }

    /// Several changes are analysed once, with the text that the last one gives
    pub fn text_documents_did_change(&mut self, changes: &[DidChangeTextDocumentParams]) {
        let mut changed = false;
        for params in changes {
            let file_name = uri_to_file_name(&params.text_document.uri);
            if let Some(source) = self.project.get_source(&file_name) {
                for content_change in params.content_changes.iter() {
                    let range = content_change.range.map(from_lsp_range);
                    source.change(range.as_ref(), &content_change.text);
                }
                self.project.update_source(&source);
                changed = true;
            } else if self.settings.non_project_file_handling != NonProjectFileHandling::Ignore {
                self.message(Message::error(format!(
                    "Changing file {} that is not part of the project",
                    file_name.to_string_lossy()
                )));
            }
        }
        if changed {
            self.semantic_token_cache.clear();
            self.publish_diagnostics();
        }
    }

    pub fn text_document_declaration(
        &mut self,
        params: &TextDocumentPositionParams,
    ) -> Option<Location> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;

        let ent = self
            .project
            .find_declaration(&source, from_lsp_pos(params.position))?;
        Some(srcpos_to_location(ent.decl_pos()?))
    }

    pub fn text_document_definition(
        &mut self,
        params: &TextDocumentPositionParams,
    ) -> Option<Location> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;

        let ent = self
            .project
            .find_definition(&source, from_lsp_pos(params.position))?;
        Some(srcpos_to_location(ent.decl_pos()?))
    }

    pub fn text_document_type_definition(
        &mut self,
        params: &TextDocumentPositionParams,
    ) -> Option<Location> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;

        let ent = self
            .project
            .find_type_definition(&source, from_lsp_pos(params.position))?;
        Some(srcpos_to_location(ent.decl_pos()?))
    }

    pub fn text_document_implementation(
        &mut self,
        params: &TextDocumentPositionParams,
    ) -> Option<GotoDefinitionResponse> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;

        let ents = self
            .project
            .find_implementation(&source, from_lsp_pos(params.position));

        Some(GotoDefinitionResponse::Array(
            ents.into_iter()
                .filter_map(|ent| ent.decl_pos().map(srcpos_to_location))
                .collect(),
        ))
    }

    pub fn text_document_hover(&mut self, params: &TextDocumentPositionParams) -> Option<Hover> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;
        let ent = self
            .project
            .find_declaration(&source, from_lsp_pos(params.position))?;

        // One string: lsp-ui-doc drops language-tagged parts of a MarkedString array
        let value = self.describe(ent)?.text(Some(HOVER_TREE_LINES));

        Some(Hover {
            contents: HoverContents::Scalar(MarkedString::LanguageString(LanguageString {
                language: "vhdl".to_string(),
                value,
            })),
            range: None,
        })
    }

    pub fn text_document_references(&mut self, params: &ReferenceParams) -> Vec<Location> {
        let ent = self
            .project
            .get_source(&uri_to_file_name(
                &params.text_document_position.text_document.uri,
            ))
            .and_then(|source| {
                self.project.find_declaration(
                    &source,
                    from_lsp_pos(params.text_document_position.position),
                )
            });

        if let Some(ent) = ent {
            self.project
                .find_all_references(ent)
                .iter()
                .map(srcpos_to_location)
                .collect()
        } else {
            Vec::new()
        }
    }

    pub fn document_highlight(
        &mut self,
        params: &TextDocumentPositionParams,
    ) -> Option<Vec<DocumentHighlight>> {
        let source = self
            .project
            .get_source(&uri_to_file_name(&params.text_document.uri))?;

        let ent = self
            .project
            .find_declaration(&source, from_lsp_pos(params.position))?;

        Some(
            self.project
                .find_all_references_in_source(&source, ent)
                .iter()
                .map(|pos| DocumentHighlight {
                    range: to_lsp_range(pos.range()),
                    kind: Some(DocumentHighlightKind::TEXT),
                })
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use crate::vhdl_server::type_tree::tests::TypeFixture;
    use lsp_types::{
        HoverContents, LanguageString, MarkedString, Position, TextDocumentIdentifier,
        TextDocumentPositionParams,
    };
    use pretty_assertions::assert_eq;

    #[test]
    fn hover_shows_the_type_tree() {
        let mut fx = TypeFixture::new();
        let uri = fx.uri.clone();
        let mut hover = |line: u32, character: u32| {
            let hover = fx.server.text_document_hover(&TextDocumentPositionParams {
                text_document: TextDocumentIdentifier { uri: uri.clone() },
                position: Position { line, character },
            })?;
            match hover.contents {
                HoverContents::Scalar(MarkedString::LanguageString(LanguageString {
                    language,
                    value,
                })) => {
                    assert_eq!(language, "vhdl");
                    Some(value)
                }
                other => panic!("{other:?}"),
            }
        };

        assert_eq!(
            hover(8, 10).unwrap(),
            "\
signal pair_s : pair_t;

pair_s : pair_t                       -- 5 bits
├─ lo : std_logic_vector(3 downto 0)  -- 4 bits
└─ hi : std_logic"
        );
        // Nothing to add
        assert_eq!(hover(9, 10).unwrap(), "signal plain_s : std_logic;");

        let big = hover(TypeFixture::BIG_LINE, 10).unwrap();
        assert!(
            big.starts_with("signal big_s : big_t;\n\nbig_s : big_t "),
            "{big}"
        );
        let tree: Vec<&str> = big.lines().skip(2).collect();
        assert_eq!(tree.len(), 40);
        assert_eq!(tree.last(), Some(&"… 12 more lines"));
    }
}
