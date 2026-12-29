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
mod drivers;
mod llm;
mod locate;
mod mutate;
mod replay;
mod score;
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
        #[command(flatten)]
        claude: ClaudeArgs,
    },
    /// Scores the debugger on cases with held-back answers; one row per case.
    ///
    /// Exits 0 only if every target is met.
    Score {
        /// Directory of case directories.
        #[arg(long)]
        cases: PathBuf,
        /// Directory of `<id>.toml` answers.
        #[arg(long)]
        answers: PathBuf,
        /// Root that answer paths (hidden tests) are relative to [default: parent of answers].
        #[arg(long)]
        hidden_root: Option<PathBuf>,
        /// Where reports are cached (`<id>.json`).
        #[arg(long)]
        reports: PathBuf,
        /// Other rankings to compare with, as NAME=DIR of `<id>.json`.
        #[arg(long)]
        baseline: Vec<String>,
        /// Re-run cases even if a cached report exists.
        #[arg(long)]
        fresh: bool,
        /// Only cases whose id contains this.
        #[arg(long)]
        only: Option<String>,
        /// Cases scored in parallel.
        #[arg(long, default_value_t = 1)]
        jobs: usize,
        /// Simulator runs in parallel per case.
        #[arg(long, default_value_t = 3)]
        workers: usize,
        /// Time limit per case in seconds.
        #[arg(long, default_value_t = 600)]
        budget: u64,
        /// Write rows as JSON here.
        #[arg(long)]
        json: Option<PathBuf>,
        #[command(flatten)]
        claude: ClaudeArgs,
    },
    /// Ranks the lines driving the wrong signal, nearest first.
    Drivers {
        case: PathBuf,
        /// The wrong signal (default: from the failing check).
        #[arg(long)]
        signal: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Rebuilds every internal signal of a recorded-input capture.
    Replay {
        case: PathBuf,
        /// Held-back internal values (CSV, one row per clock) to compare.
        #[arg(long)]
        probes: Option<PathBuf>,
        /// Write a waveform of every signal.
        #[arg(long)]
        vcd: Option<PathBuf>,
        /// Write every signal per clock as CSV.
        #[arg(long)]
        csv: Option<PathBuf>,
        /// Print the summary as JSON.
        #[arg(long)]
        json: bool,
        /// Write a simulation case that replays the recording in a testbench.
        #[arg(long)]
        make_bench: Option<PathBuf>,
        /// Keep intermediate files (netlist, libraries) in this directory.
        #[arg(long)]
        work: Option<PathBuf>,
    },
}

#[derive(clap::Args, Debug, Clone)]
struct ClaudeArgs {
    /// Ask Claude for suspects and patches; patches are tested like edits.
    #[arg(long)]
    llm: bool,
    /// Let Claude work as an agent with tools in a copy of the case (implies --llm).
    #[arg(long)]
    llm_agent: bool,
    /// Directory the agent must not see (repeatable), e.g. the answers.
    #[arg(long)]
    hide: Vec<PathBuf>,
    /// Independent Claude answers to merge by vote.
    #[arg(long, default_value_t = 1)]
    llm_runs: usize,
}

impl ClaudeArgs {
    fn apply(self, o: &mut locate::Options) {
        o.llm = self.llm || self.llm_agent;
        o.llm_agent = self.llm_agent;
        o.hide = self.hide;
        o.llm_runs = self.llm_runs;
    }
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
            claude,
        } => {
            let case = case::Case::load(&case)?;
            let mut opts = locate::Options {
                lines,
                time_budget: std::time::Duration::from_secs(budget),
                verbose,
                ..Default::default()
            };
            claude.apply(&mut opts);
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
        Command::Drivers { case, signal, json } => drivers_cmd(&case, signal, json),
        Command::Replay {
            case,
            probes,
            vcd,
            csv,
            json,
            make_bench,
            work,
        } => {
            let opts = replay::Options {
                probes,
                vcd,
                csv,
                json,
                make_bench,
                work,
            };
            let ok = replay::run(&case, &opts)?;
            std::process::exit(i32::from(!ok));
        }
        Command::Score {
            cases,
            answers,
            hidden_root,
            reports,
            baseline,
            fresh,
            only,
            jobs,
            workers,
            budget,
            json,
            claude,
        } => {
            let ok = run_score(
                cases,
                answers,
                hidden_root,
                reports,
                baseline,
                fresh,
                only,
                jobs,
                workers,
                budget,
                json,
                claude,
            )?;
            std::process::exit(i32::from(!ok));
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_score(
    cases: PathBuf,
    answers: PathBuf,
    hidden_root: Option<PathBuf>,
    reports: PathBuf,
    baseline: Vec<String>,
    fresh: bool,
    only: Option<String>,
    jobs: usize,
    workers: usize,
    budget: u64,
    json: Option<PathBuf>,
    claude: ClaudeArgs,
) -> Result<bool> {
    std::fs::create_dir_all(&reports)?;
    let baselines: Vec<(String, PathBuf)> = baseline
        .iter()
        .map(|b| {
            let (n, d) = b.split_once('=').unwrap_or((b, b));
            (n.to_string(), PathBuf::from(d))
        })
        .collect();
    let args = score::ScoreArgs {
        cases,
        answers,
        hidden_root,
        reports,
        baselines: baselines.clone(),
        fresh,
        only,
        opts: {
            let mut o = locate::Options {
                workers,
                time_budget: std::time::Duration::from_secs(budget),
                ..Default::default()
            };
            claude.apply(&mut o);
            o
        },
    };
    let ids = score::case_ids(&args)?;
    eprintln!("scoring {} cases", ids.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let rows = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..jobs.max(1) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let Some(id) = ids.get(i) else { break };
                let row = score::score_case(&args, id);
                eprintln!(
                    "[{}/{}] {} rank {:?} {:.0}s{}",
                    i + 1,
                    ids.len(),
                    id,
                    row.rank,
                    row.seconds,
                    row.error
                        .as_deref()
                        .map(|e| format!(" ERROR {e}"))
                        .unwrap_or_default()
                );
                rows.lock().unwrap().push(row);
            });
        }
    });
    let mut rows = rows.into_inner().unwrap();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    if let Some(j) = json {
        std::fs::write(j, serde_json::to_string_pretty(&rows)?)?;
    }
    let names: Vec<String> = baselines.into_iter().map(|(n, _)| n).collect();
    Ok(score::summarise(&rows, &names))
}

fn drivers_cmd(case: &std::path::Path, signal: Vec<String>, json: bool) -> Result<()> {
    let case = case::Case::load(case)?;
    let wrong = if signal.is_empty() {
        drivers::wrong_signals(&case, &drivers::failing_log(&case)?)
    } else {
        signal
    };
    let ranking = drivers::rank(&case, &drivers::distances(&case, &wrong)?);
    if json {
        let ranking: Vec<_> = ranking
            .iter()
            .map(|(f, l, d)| serde_json::json!({"file": case.rel(f), "line": l, "distance": d}))
            .collect();
        let out = serde_json::json!({"case": case.id, "wrong": wrong, "ranking": ranking});
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!("case {}: wrong {}", case.id, wrong.join(", "));
        let mut srcs = std::collections::HashMap::new();
        for (i, (f, l, d)) in ranking.iter().enumerate() {
            let src = srcs
                .entry(f.clone())
                .or_insert_with(|| std::fs::read(f).unwrap_or_default());
            let text = locate::line_text(src, *l);
            println!(
                "{:>3}. {}:{}  d={}  [{}]",
                i + 1,
                case.rel(f).display(),
                l,
                d,
                text
            );
        }
    }
    Ok(())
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
