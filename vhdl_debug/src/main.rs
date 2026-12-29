// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod case;
mod coverage;
mod locate;
mod mutate;
mod sim;
mod tokens;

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
    /// Finds the line that caused the failing test and a tested fix.
    Locate {
        case: PathBuf,
        /// Print the report as JSON.
        #[arg(long)]
        json: bool,
        /// Number of top lines to try edits on.
        #[arg(long, default_value_t = 40)]
        lines: usize,
        /// Parallel simulator runs.
        #[arg(long)]
        workers: Option<usize>,
        /// Time limit in seconds.
        #[arg(long, default_value_t = 900)]
        budget: u64,
        /// How many ranked lines to print.
        #[arg(long, default_value_t = 10)]
        top: usize,
        #[arg(short, long)]
        verbose: bool,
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
            let tmp = tempfile::tempdir()?;
            let ws = sim::Workspace::create(&case, tmp.path())?;
            let mut bad = 0;
            for t in &case.tests {
                let r = ws.run(t, &sim::RunOptions::default())?;
                let ok = r.passed == (t.expect == case::Expect::Pass);
                if !r.passed && std::env::var_os("VHDL_DEBUG_LOG").is_some() {
                    eprintln!("{}", r.log);
                }
                bad += usize::from(!ok);
                println!(
                    "{} {} (expect {:?}, {:.1}s)",
                    if r.passed { "PASS" } else { "FAIL" },
                    t.name,
                    t.expect,
                    r.elapsed.as_secs_f64()
                );
            }
            std::process::exit(i32::from(bad > 0));
        }
        Command::Locate {
            case,
            json,
            lines,
            workers,
            budget,
            top,
            verbose,
        } => {
            let case = case::Case::load(&case)?;
            let mut opts = locate::Options {
                lines,
                time_budget: std::time::Duration::from_secs(budget),
                verbose,
                ..Default::default()
            };
            if let Some(w) = workers {
                opts.workers = w;
            }
            let report = locate::locate(&case, &opts)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                print_report(&report, top);
            }
            Ok(())
        }
    }
}

fn print_report(r: &locate::Report, top: usize) {
    println!("case {}: failing test {}", r.case, r.failing_test);
    println!("failure: {}", r.failure);
    println!(
        "verdict: {} ({} edits tried, {:.0}s)",
        r.verdict, r.mutants_tried, r.seconds
    );
    for n in &r.notes {
        println!("note: {n}");
    }
    for (i, c) in r.candidates.iter().take(top).enumerate() {
        println!(
            "{:>2}. {}:{}  score {:.2}  [{}]",
            i + 1,
            c.file.display(),
            c.line,
            c.score,
            c.text
        );
        if let Some(f) = c.fixes.first() {
            println!(
                "    fix: {} (keeps {}/{} passing tests)",
                f.what, f.kept, f.of
            );
        }
    }
    if let Some(f) = r.candidates.first().and_then(|c| c.fixes.first()) {
        println!("\nbest fix:\n{}", f.diff);
    }
}
