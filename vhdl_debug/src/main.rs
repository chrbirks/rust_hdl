// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod case;

#[derive(Parser)]
#[command(
    version,
    about = "Replays VHDL failures and points to the line that caused them"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Runs the tests of a case and reports pass/fail.
    Run {
        case: PathBuf,
        /// Extra manifest with hidden tests.
        #[arg(long)]
        extra: Vec<PathBuf>,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::Run { case, extra } => {
            let mut case = case::Case::load(&case)?;
            for e in &extra {
                case.add_extra(e)?;
            }
            println!(
                "{}: {} files, {} tests",
                case.id,
                case.files.len(),
                case.tests.len()
            );
            Ok(())
        }
    }
}
