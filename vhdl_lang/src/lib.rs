// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2018, Olof Kraigher olof.kraigher@gmail.com
#![allow(clippy::upper_case_acronyms)]
#![allow(clippy::large_enum_variant)]
#![allow(clippy::result_large_err)]
#![warn(rust_2018_idioms, future_incompatible)]

#[macro_use]
extern crate vhdl_lang_macros;
extern crate self as vhdl_lang;

#[macro_use]
pub mod ast;
#[macro_use]
mod analysis;
mod config;
mod data;
mod file_inventory;
mod lint;
mod named_entity;
mod project;
mod syntax;

mod completion;
mod formatting;
mod signature_help;
mod standard;
mod type_tree;

pub use crate::config::{Case, Config, LibraryConfig, ResolvedFiles};
pub use crate::data::{
    Diagnostic, ErrorCode, Latin1String, Message, MessageHandler, MessagePrinter, MessageType,
    NullDiagnostics, NullMessages, Position, Range, Severity, SeverityMap, Source, SrcPos,
};
pub use crate::file_inventory::{
    FileInventory, FileReport, FileStatus, Hint, PatternHit, DEFAULT_EXTENSIONS,
};
pub use formatting::VHDLFormatter;

pub use crate::analysis::EntHierarchy;
pub use crate::named_entity::{
    AnyEnt, AnyEntKind, Concurrent, Design, EntRef, EntityId, HasEntityId, InterfaceEnt, Object,
    Overloaded, Reference, Related, Sequential, Type,
};

pub use crate::project::{Project, SourceFile};
pub use crate::syntax::{
    kind_str, HasTokenSpan, ParserResult, Token, TokenAccess, TokenId, TokenSpan, VHDLParser,
};

pub use completion::{list_completion_options, CompletionItem};
pub use signature_help::{signature_help, SignatureHelp, SignatureInformation};
pub use standard::VHDLStandard;
pub use type_tree::{TypeNode, TypeTree};
