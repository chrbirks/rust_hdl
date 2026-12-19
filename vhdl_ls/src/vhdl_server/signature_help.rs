// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

use crate::vhdl_server::{from_lsp_pos, uri_to_file_name, VHDLServer};
use lsp_types::{
    ParameterInformation, ParameterLabel, SignatureHelp, SignatureHelpParams, SignatureInformation,
};

/// The characters after which the client asks for signature help
pub(crate) const TRIGGER_CHARACTERS: [&str; 2] = ["(", ","];

impl VHDLServer {
    pub fn text_document_signature_help(
        &mut self,
        params: &SignatureHelpParams,
    ) -> Option<SignatureHelp> {
        let position = &params.text_document_position_params;
        let source = self
            .project
            .get_source(&uri_to_file_name(&position.text_document.uri))?;
        let help = self
            .project
            .signature_help(&source, from_lsp_pos(position.position))?;
        Some(to_lsp_signature_help(
            help,
            self.client_supports_label_offsets(),
        ))
    }

    /// Whether the client accepts a formal as a range of the signature label
    fn client_supports_label_offsets(&self) -> bool {
        let try_fun = || {
            self.init_params
                .as_ref()?
                .capabilities
                .text_document
                .as_ref()?
                .signature_help
                .as_ref()?
                .signature_information
                .as_ref()?
                .parameter_information
                .as_ref()?
                .label_offset_support
        };
        try_fun().unwrap_or(false)
    }
}

fn to_lsp_signature_help(help: vhdl_lang::SignatureHelp, label_offsets: bool) -> SignatureHelp {
    let active_parameter = help
        .signatures
        .get(help.active_signature)
        .and_then(|signature| signature.active_parameter)
        .map(|idx| idx as u32);
    SignatureHelp {
        active_signature: Some(help.active_signature as u32),
        // Left out when no formal is active. `null` would say so, but it takes
        // a client that declares `noActiveParameterSupport` (LSP 3.18).
        active_parameter,
        signatures: help
            .signatures
            .into_iter()
            .map(|signature| to_lsp_signature(signature, label_offsets))
            .collect(),
    }
}

fn to_lsp_signature(
    signature: vhdl_lang::SignatureInformation,
    label_offsets: bool,
) -> SignatureInformation {
    let units: Vec<u16> = if label_offsets {
        Vec::new()
    } else {
        signature.label.encode_utf16().collect()
    };
    let parameters = signature
        .parameters
        .iter()
        .map(|range| ParameterInformation {
            label: if label_offsets {
                ParameterLabel::LabelOffsets([range.start as u32, range.end as u32])
            } else {
                ParameterLabel::Simple(String::from_utf16_lossy(&units[range.clone()]))
            },
            documentation: None,
        })
        .collect();
    SignatureInformation {
        label: signature.label,
        documentation: None,
        parameters: Some(parameters),
        active_parameter: signature.active_parameter.map(|idx| idx as u32),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vhdl_server::tests::{
        expect_loaded_config_messages, initialize_server, setup_server, temp_root_uri,
        write_config, write_file,
    };
    use lsp_types::{Position, TextDocumentIdentifier, TextDocumentPositionParams, Url};
    use pretty_assertions::assert_eq;

    #[allow(clippy::single_range_in_vec_init)]
    fn help() -> vhdl_lang::SignatureHelp {
        vhdl_lang::SignatureHelp {
            signatures: vec![
                vhdl_lang::SignatureInformation {
                    label: "function f(a : bit) return bit".to_owned(),
                    parameters: vec![11..18],
                    active_parameter: None,
                },
                vhdl_lang::SignatureInformation {
                    label: "function f(a : bit; b : bit) return bit".to_owned(),
                    parameters: vec![11..18, 20..27],
                    active_parameter: Some(1),
                },
            ],
            active_signature: 1,
        }
    }

    #[test]
    fn formals_are_ranges_of_the_label() {
        let help = to_lsp_signature_help(help(), true);
        assert_eq!(help.active_signature, Some(1));
        assert_eq!(help.active_parameter, Some(1));
        let labels = |idx: usize| -> Vec<ParameterLabel> {
            let parameters = help.signatures[idx].parameters.clone().unwrap();
            parameters.into_iter().map(|param| param.label).collect()
        };
        assert_eq!(labels(0), vec![ParameterLabel::LabelOffsets([11, 18])]);
        assert_eq!(
            labels(1),
            vec![
                ParameterLabel::LabelOffsets([11, 18]),
                ParameterLabel::LabelOffsets([20, 27])
            ]
        );
        assert_eq!(help.signatures[0].active_parameter, None);
        assert_eq!(help.signatures[1].active_parameter, Some(1));
    }

    #[test]
    fn formals_are_texts_for_a_client_without_label_offsets() {
        let help = to_lsp_signature_help(help(), false);
        let parameters = help.signatures[1].parameters.clone().unwrap();
        assert_eq!(
            parameters
                .into_iter()
                .map(|param| param.label)
                .collect::<Vec<_>>(),
            vec![
                ParameterLabel::Simple("a : bit".to_owned()),
                ParameterLabel::Simple("b : bit".to_owned())
            ]
        );
    }

    #[test]
    fn no_active_formal_leaves_the_field_out() {
        let mut help = help();
        help.active_signature = 0;
        let help = to_lsp_signature_help(help, true);
        assert_eq!(help.active_parameter, None);
        let json = serde_json::to_value(&help).unwrap();
        assert!(json.get("activeParameter").is_none(), "{json}");
        assert!(json["signatures"][0].get("activeParameter").is_none());
        assert_eq!(json["signatures"][1]["activeParameter"], 1);
    }

    #[test]
    fn signature_help_for_a_project_file() {
        let (mock, mut server) = setup_server();
        let (_tempdir, root_uri) = temp_root_uri();
        let uri = write_file(
            &root_uri,
            "top.vhd",
            "\
entity top is
  port (s : out integer);
end entity;

architecture a of top is
  function double(value : integer) return integer is
  begin
    return 2 * value;
  end function;
begin
  s <= double(1);
end architecture;
",
        );
        // The standard library declares the types that the file uses
        let standard = concat!(env!("CARGO_MANIFEST_DIR"), "/../vhdl_libraries/std/*.vhd");
        let config_uri = write_config(
            &root_uri,
            format!(
                "[libraries]\nstd.files = ['{standard}']\nstd.is_third_party = true\nlib.files = ['*.vhd']\n"
            ),
        );
        expect_loaded_config_messages(&mock, &config_uri);
        initialize_server(&mut server, root_uri.clone());

        let mut request = |uri: &Url, character: u32| {
            server.text_document_signature_help(&SignatureHelpParams {
                context: None,
                text_document_position_params: TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    position: Position {
                        line: 10,
                        character,
                    },
                },
                work_done_progress_params: Default::default(),
            })
        };
        let help = request(&uri, 14).unwrap();
        assert_eq!(
            help.signatures[0].label,
            "function double(value : integer) return integer"
        );
        assert_eq!(help.active_parameter, Some(0));
        // The test client does not declare support for label offsets
        assert_eq!(
            help.signatures[0].parameters.as_ref().unwrap()[0].label,
            ParameterLabel::Simple("value : integer".to_owned())
        );
        // Before the parenthesis
        assert_eq!(request(&uri, 13), None);
        // A file that the project does not have
        assert_eq!(request(&root_uri.join("missing.vhd").unwrap(), 14), None);
    }
}
