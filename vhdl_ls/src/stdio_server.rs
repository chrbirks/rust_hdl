// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2018, Olof Kraigher olof.kraigher@gmail.com

//! This module handles setting up `VHDLServer` for `stdio` communication.
//! It also contains the main event loop for handling incoming messages from the LSP client and
//! dispatching them to the appropriate server methods.

use lsp_server::{Connection, ExtractError, Request, RequestId};
use lsp_types::{notification, request, InitializeParams};
use serde_json::Value;

use std::{cell::RefCell, rc::Rc};

use crate::rpc_channel::{RpcChannel, SharedRpcChannel};
use crate::vhdl_server::VHDLServer;
use crate::vhdl_server::VHDLServerSettings;

/// Set up the IO channel for `stdio` and start the VHDL language server.
pub fn start(settings: VHDLServerSettings) {
    let (connection, io_threads) = Connection::stdio();
    let connection_rpc = Rc::new(ConnectionRpcChannel::new(queue_incoming(connection)));
    let rpc = SharedRpcChannel::new(connection_rpc.clone());
    let mut server = VHDLServer::new_settings(rpc, settings);
    connection_rpc.handle_initialization(&mut server);
    connection_rpc.main_event_loop(server);

    io_threads.join().unwrap();
}

/// Wrapper for Connection implementing RpcChannel + Clone
/// and keeping track of outgoing request IDs.
/// The standard input is read one message at a time, the next one when the
/// previous one is taken. Move the messages to a queue as they arrive, so that
/// the server sees what waits behind the message that it handles.
fn queue_incoming(connection: Connection) -> Connection {
    let Connection { sender, receiver } = connection;
    let (queue, queued) = crossbeam_channel::unbounded();
    std::thread::spawn(move || {
        for message in receiver {
            if queue.send(message).is_err() {
                break;
            }
        }
    });
    Connection {
        sender,
        receiver: queued,
    }
}

#[derive(Clone)]
struct ConnectionRpcChannel {
    connection: Rc<Connection>,
    next_outgoing_request_id: Rc<RefCell<i32>>,
}

struct RequestDispatcher<'a> {
    request: Option<lsp_server::Request>,
    server: &'a mut VHDLServer,
    channel: &'a ConnectionRpcChannel,
}

impl<'a> RequestDispatcher<'a> {
    pub fn new(
        request: lsp_server::Request,
        server: &'a mut VHDLServer,
        channel: &'a ConnectionRpcChannel,
    ) -> RequestDispatcher<'a> {
        RequestDispatcher {
            request: Some(request),
            server,
            channel,
        }
    }

    #[must_use]
    pub fn on<R>(
        mut self,
        handler: impl FnOnce(&mut VHDLServer, R::Params) -> R::Result,
    ) -> RequestDispatcher<'a>
    where
        R: lsp_types::request::Request,
    {
        let Some(request) = self.request.take() else {
            return self;
        };

        if request.method != R::METHOD {
            self.request = Some(request);
            return self;
        }

        self.handle::<R>(request, handler);

        self
    }

    fn handle<R>(
        &mut self,
        req: lsp_server::Request,
        handler: impl FnOnce(&mut VHDLServer, R::Params) -> R::Result,
    ) where
        R: lsp_types::request::Request,
    {
        let id = req.id;

        let params: R::Params = match serde_json::from_value(req.params) {
            Ok(params) => params,
            Err(err) => {
                self.channel.send_response(lsp_server::Response::new_err(
                    id,
                    lsp_server::ErrorCode::InvalidParams as i32,
                    err.to_string(),
                ));
                return;
            }
        };

        let response = lsp_server::Response::new_ok(id, handler(self.server, params));

        self.channel.send_response(response);
    }

    pub fn finish(self) {
        if let Some(request) = self.request {
            debug!("Unhandled request: {request:?}");
            self.channel.send_response(lsp_server::Response::new_err(
                request.id,
                lsp_server::ErrorCode::MethodNotFound as i32,
                "Unknown request".to_string(),
            ));
        }
    }
}

impl RpcChannel for ConnectionRpcChannel {
    /// Send notification to the client.
    fn send_notification(&self, method: String, params: Value) {
        let notification = lsp_server::Notification { method, params };

        trace!("Sending notification: {notification:?}");
        self.connection.sender.send(notification.into()).unwrap();
    }

    /// Send request to the client.
    fn send_request(&self, method: String, params: Value) {
        let request_id = self.next_outgoing_request_id.replace_with(|&mut id| id + 1);

        let request = Request::new(RequestId::from(request_id), method, params);
        self.connection.sender.send(request.into()).unwrap();
    }
}

impl ConnectionRpcChannel {
    fn new(connection: Connection) -> Self {
        Self {
            connection: Rc::new(connection),
            next_outgoing_request_id: Rc::new(RefCell::new(0)),
        }
    }

    /// Wait for initialize request from the client and let the server respond to it.
    fn handle_initialization(&self, server: &mut VHDLServer) {
        let (initialize_id, initialize_params) = self.connection.initialize_start().unwrap();
        let initialize_params =
            serde_json::from_value::<InitializeParams>(initialize_params).unwrap();
        let initialize_result = server.initialize_request(initialize_params);
        self.connection
            .initialize_finish(
                initialize_id,
                serde_json::to_value(initialize_result).unwrap(),
            )
            .unwrap();

        server.initialized_notification();
    }

    /// Main event loop handling incoming messages from the client.
    fn main_event_loop(&self, mut server: VHDLServer) {
        info!("Language server initialized, waiting for messages ...");
        // A message that was taken from the queue while merging file events
        let mut next_message = None;
        loop {
            let message = match next_message.take() {
                Some(message) => message,
                None => match self.connection.receiver.recv() {
                    Ok(message) => message,
                    Err(_) => break,
                },
            };
            trace!("Received message: {message:?}");
            match message {
                lsp_server::Message::Request(request) => {
                    match self.connection.handle_shutdown(&request) {
                        Ok(should_exit) => {
                            if should_exit {
                                server.shutdown_server();
                                server.exit_notification();
                            } else {
                                self.handle_request(&mut server, request)
                            }
                        }
                        Err(err) => panic!("{err:?}"),
                    }
                }
                lsp_server::Message::Notification(mut notification) => {
                    if is_text_change(&notification) {
                        let (changes, next) = self.take_queued_text_changes(notification);
                        server.text_documents_did_change(&changes);
                        next_message = next;
                        continue;
                    }
                    if is_watched_files_change(&notification) {
                        next_message = self.merge_queued_file_changes(&mut notification);
                    }
                    self.handle_notification(&mut server, notification);
                }
                lsp_server::Message::Response(response) => {
                    self.handle_response(&mut server, &response)
                }
            };
        }
    }

    /// Append the file events that are already queued, so that a burst of events,
    /// as after switching branches, is handled once and not event by event.
    /// Returns the first queued message of another kind, to be handled next.
    fn merge_queued_file_changes(
        &self,
        notification: &mut lsp_server::Notification,
    ) -> Option<lsp_server::Message> {
        while let Ok(message) = self.connection.receiver.try_recv() {
            match message {
                lsp_server::Message::Notification(mut queued)
                    if is_watched_files_change(&queued) =>
                {
                    if let (Some(changes), Some(Value::Array(queued))) = (
                        notification
                            .params
                            .get_mut("changes")
                            .and_then(Value::as_array_mut),
                        queued.params.get_mut("changes").map(Value::take),
                    ) {
                        changes.extend(queued);
                    }
                }
                message => return Some(message),
            }
        }
        None
    }

    /// Take the text changes that are already queued behind a text change, so that
    /// text which arrives faster than it is analysed is analysed once and not
    /// change by change.
    /// Returns the first queued message of another kind, to be handled next.
    fn take_queued_text_changes(
        &self,
        notification: lsp_server::Notification,
    ) -> (
        Vec<lsp_types::DidChangeTextDocumentParams>,
        Option<lsp_server::Message>,
    ) {
        use lsp_types::notification::Notification;
        let extract = |notification: lsp_server::Notification| {
            notification
                .extract(notification::DidChangeTextDocument::METHOD)
                .unwrap_or_else(|err| panic!("{err:?}"))
        };
        let mut changes = vec![extract(notification)];
        loop {
            match self.connection.receiver.try_recv() {
                Ok(lsp_server::Message::Notification(queued)) if is_text_change(&queued) => {
                    changes.push(extract(queued))
                }
                Ok(message) => return (changes, Some(message)),
                Err(_) => return (changes, None),
            }
        }
    }

    /// Send responses (to requests sent by the client) back to the client.
    fn send_response(&self, response: lsp_server::Response) {
        trace!("Sending response: {response:?}");
        self.connection.sender.send(response.into()).unwrap();
    }

    /// Handle incoming requests from the client.
    fn handle_request(&self, server: &mut VHDLServer, request: lsp_server::Request) {
        trace!("Handling request: {request:?}");

        RequestDispatcher::new(request, server, self)
            .on::<request::GotoDeclaration>(|server, params| {
                server
                    .text_document_declaration(&params.text_document_position_params)
                    .map(lsp_types::GotoDefinitionResponse::Scalar)
            })
            .on::<request::GotoDefinition>(|server, params| {
                server
                    .text_document_definition(&params.text_document_position_params)
                    .map(lsp_types::GotoDefinitionResponse::Scalar)
            })
            .on::<request::GotoTypeDefinition>(|server, params| {
                server
                    .text_document_type_definition(&params.text_document_position_params)
                    .map(lsp_types::GotoDefinitionResponse::Scalar)
            })
            .on::<request::GotoImplementation>(|server, params| {
                server.text_document_implementation(&params.text_document_position_params)
            })
            .on::<request::Rename>(|server, params| server.rename(&params))
            .on::<request::PrepareRenameRequest>(|server, params| server.prepare_rename(&params))
            .on::<request::WorkspaceSymbolRequest>(|server, params| {
                server.workspace_symbol(&params)
            })
            .on::<request::DocumentSymbolRequest>(|server, params| server.document_symbol(&params))
            .on::<request::DocumentHighlightRequest>(|server, params| {
                server.document_highlight(&params.text_document_position_params)
            })
            .on::<request::HoverRequest>(|server, params| {
                server.text_document_hover(&params.text_document_position_params)
            })
            .on::<request::References>(|server, params| {
                server.text_document_references(&params).into()
            })
            .on::<request::Completion>(|server, params| server.request_completion(&params))
            .on::<request::ResolveCompletionItem>(|server, params| {
                server.resolve_completion_item(&params)
            })
            .on::<request::SignatureHelpRequest>(|server, params| {
                server.text_document_signature_help(&params)
            })
            .on::<request::ExecuteCommand>(|server, params| server.execute_command(&params))
            .on::<request::SemanticTokensFullRequest>(|server, params| {
                server.semantic_tokens_full(&params)
            })
            .on::<request::SemanticTokensRangeRequest>(|server, params| {
                server.semantic_tokens_range(&params)
            })
            .finish();
    }

    /// Handle incoming notifications from the client.
    fn handle_notification(&self, server: &mut VHDLServer, notification: lsp_server::Notification) {
        fn extract<N>(
            notification: lsp_server::Notification,
        ) -> Result<N::Params, lsp_server::Notification>
        where
            N: notification::Notification,
            N::Params: serde::de::DeserializeOwned,
        {
            notification.extract(N::METHOD).map_err(|e| match e {
                ExtractError::MethodMismatch(n) => n,
                err @ ExtractError::JsonError { .. } => {
                    panic!("{err:?}");
                }
            })
        }

        trace!("Handling notification: {notification:?}");
        // textDocument/didChange
        let notification = match extract::<notification::DidChangeTextDocument>(notification) {
            Ok(params) => return server.text_document_did_change_notification(&params),
            Err(notification) => notification,
        };
        // textDocument/didOpen
        let notification = match extract::<notification::DidOpenTextDocument>(notification) {
            Ok(params) => return server.text_document_did_open_notification(&params),
            Err(notification) => notification,
        };
        // textDocument/didClose
        let notification = match extract::<notification::DidCloseTextDocument>(notification) {
            Ok(params) => return server.text_document_did_close_notification(&params),
            Err(notification) => notification,
        };
        // workspace.didChangeWatchedFiles
        let notification = match extract::<notification::DidChangeWatchedFiles>(notification) {
            Ok(params) => return server.workspace_did_change_watched_files(&params),
            Err(notification) => notification,
        };
        let notification = match extract::<notification::DidCreateFiles>(notification) {
            Ok(params) => return server.workspace_did_create_files(&params),
            Err(notification) => notification,
        };
        let notification = match extract::<notification::DidRenameFiles>(notification) {
            Ok(params) => return server.workspace_did_rename_files(&params),
            Err(notification) => notification,
        };
        let notification = match extract::<notification::DidDeleteFiles>(notification) {
            Ok(params) => return server.workspace_did_delete_files(&params),
            Err(notification) => notification,
        };

        if !notification.method.starts_with("$/") {
            debug!("Unhandled notification: {notification:?}");
        }
    }

    /// Handle incoming responses (to requests sent by us) from the client.
    fn handle_response(&self, _server: &mut VHDLServer, response: &lsp_server::Response) {
        trace!("Handling response: {response:?}");
        // We currently can ignore incoming responses as the implemented
        // outgoing requests do not require confirmation by the client.
    }
}

fn is_text_change(notification: &lsp_server::Notification) -> bool {
    use lsp_types::notification::Notification;
    notification.method == notification::DidChangeTextDocument::METHOD
}

fn is_watched_files_change(notification: &lsp_server::Notification) -> bool {
    use lsp_types::notification::Notification;
    notification.method == notification::DidChangeWatchedFiles::METHOD
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_server::{Message, Notification};
    use serde_json::json;

    fn file_change(file: &str) -> Message {
        Message::Notification(Notification {
            method: "workspace/didChangeWatchedFiles".to_owned(),
            params: json!({ "changes": [{ "uri": format!("file:///{file}"), "type": 2 }] }),
        })
    }

    fn uris(notification: &Notification) -> Vec<&str> {
        notification.params["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|change| change["uri"].as_str().unwrap())
            .collect()
    }

    fn text_change(text: &str) -> Message {
        Message::Notification(Notification {
            method: "textDocument/didChange".to_owned(),
            params: json!({
                "textDocument": { "uri": "file:///a.vhd", "version": 1 },
                "contentChanges": [{ "text": text }]
            }),
        })
    }

    /// As the standard input does: a message is handed over when it is taken
    #[test]
    fn incoming_messages_are_queued_while_the_server_is_busy() {
        let (sender, _) = crossbeam_channel::unbounded();
        let (client, receiver) = crossbeam_channel::bounded(0);
        let connection = queue_incoming(Connection { sender, receiver });
        // Returns without anything being taken from the connection
        for text in ["a", "b", "c"] {
            client.send(text_change(text)).unwrap();
        }
        drop(client);
        assert_eq!(connection.receiver.iter().count(), 3);
    }

    #[test]
    fn queued_text_changes_are_taken_up_to_the_next_other_message() {
        let (server_side, client_side) = Connection::memory();
        let channel = ConnectionRpcChannel::new(server_side);
        let request = Message::Request(lsp_server::Request {
            id: 1.into(),
            method: "textDocument/completion".to_owned(),
            params: json!({}),
        });
        for message in [
            text_change("b"),
            text_change("c"),
            request,
            text_change("d"),
        ] {
            client_side.sender.send(message).unwrap();
        }
        let texts = |changes: &[lsp_types::DidChangeTextDocumentParams]| {
            changes
                .iter()
                .map(|change| change.content_changes[0].text.clone())
                .collect::<Vec<_>>()
        };

        let Message::Notification(first) = text_change("a") else {
            unreachable!()
        };
        let (changes, next) = channel.take_queued_text_changes(first);
        assert_eq!(texts(&changes), vec!["a", "b", "c"]);
        let Some(Message::Request(next)) = next else {
            panic!("expected the queued request")
        };
        assert_eq!(next.method, "textDocument/completion");

        // The change behind the request stays queued
        let Ok(Message::Notification(last)) = channel.connection.receiver.recv() else {
            panic!("expected the last notification")
        };
        let (changes, next) = channel.take_queued_text_changes(last);
        assert_eq!(texts(&changes), vec!["d"]);
        assert!(next.is_none());
    }

    #[test]
    fn queued_file_changes_are_merged_up_to_the_next_other_message() {
        let (server_side, client_side) = Connection::memory();
        let channel = ConnectionRpcChannel::new(server_side);
        let other = Message::Notification(Notification {
            method: "textDocument/didOpen".to_owned(),
            params: json!({}),
        });
        for message in [
            file_change("b.vhd"),
            file_change("c.vhd"),
            other,
            file_change("d.vhd"),
        ] {
            client_side.sender.send(message).unwrap();
        }

        let Message::Notification(mut first) = file_change("a.vhd") else {
            unreachable!()
        };
        let next = channel.merge_queued_file_changes(&mut first);
        assert_eq!(
            uris(&first),
            vec!["file:///a.vhd", "file:///b.vhd", "file:///c.vhd"]
        );
        let Some(Message::Notification(next)) = next else {
            panic!("expected the queued notification")
        };
        assert_eq!(next.method, "textDocument/didOpen");

        // The event behind the other message stays queued
        let Ok(Message::Notification(mut last)) = channel.connection.receiver.recv() else {
            panic!("expected the last notification")
        };
        assert_eq!(
            channel.merge_queued_file_changes(&mut last).map(|_| ()),
            None
        );
        assert_eq!(uris(&last), vec!["file:///d.vhd"]);
    }
}
