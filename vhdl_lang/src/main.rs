// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2018, Olof Kraigher olof.kraigher@gmail.com

use clap::Parser;
use itertools::Itertools;
use std::iter::zip;
use std::path::{Path, PathBuf};
use vhdl_lang::ast::DesignFile;
use vhdl_lang::{
    Config, Diagnostic, FileInventory, FileReport, FileStatus, Message, MessageHandler,
    MessagePrinter, Project, Severity, SeverityMap, Source, VHDLFormatter, VHDLParser,
    VHDLStandard, DEFAULT_EXTENSIONS,
};

#[derive(Debug, clap::Args)]
#[group(required = true, multiple = false)]
pub struct Group {
    /// Config file in TOML format containing libraries and settings
    #[arg(short, long)]
    config: Option<String>,

    /// Format the passed file and write the contents to stdout.
    ///
    /// This is experimental and the formatting behavior will change in the future.
    #[arg(short, long)]
    format: Option<String>,
}

/// Run vhdl analysis
#[derive(Parser, Debug)]
#[command(author, version, about, long_about = None)]
struct Args {
    /// The number of threads to use. By default, the maximum is selected based on process cores
    #[arg(short = 'p', long)]
    num_threads: Option<usize>,

    /// Path to the config file for the VHDL standard libraries (i.e., IEEE std_logic_1164).
    /// If omitted, will search for these libraries in a set of standard paths
    #[arg(short = 'l', long)]
    libraries: Option<String>,

    #[clap(flatten)]
    group: Group,

    #[clap(flatten)]
    files: FileArgs,
}

/// Options that report which files the config covers instead of running the analysis
#[derive(Debug, clap::Args)]
struct FileArgs {
    /// List the files that are analyzed, grouped by library
    #[arg(long, requires = "config")]
    list_analyzed: bool,

    /// List the files that are excluded, with the patterns responsible
    #[arg(long, requires = "config")]
    list_excluded: bool,

    /// Explain whether a file is analyzed, excluded or not listed, and why.
    /// For a folder, list the files below it that are neither analyzed nor excluded.
    /// Can be given multiple times.
    #[arg(long, value_name = "PATH", requires = "config")]
    why: Vec<PathBuf>,

    /// File extension that folder scans of --why look for [default: vhd, vhdl].
    /// Can be given multiple times.
    #[arg(long, value_name = "EXT", requires = "why")]
    ext: Vec<String>,

    /// Print the file reports as JSON
    #[arg(long)]
    json: bool,
}

impl FileArgs {
    fn is_requested(&self) -> bool {
        self.list_analyzed || self.list_excluded || !self.why.is_empty()
    }
}

fn main() {
    let args = Args::parse();
    if let Some(config_path) = args.group.config {
        if args.files.is_requested() {
            report_files(&config_path, args.libraries.as_ref(), &args.files);
        } else if args.files.json {
            eprintln!("error: --json requires --list-analyzed, --list-excluded or --why");
            std::process::exit(2);
        }
        parse_and_analyze_project(&config_path, args.num_threads, args.libraries.as_ref());
    } else if let Some(format) = args.group.format {
        format_file(format);
    }
}

fn format_file(format: String) {
    let path = PathBuf::from(format);
    let parser = VHDLParser::new(VHDLStandard::default());
    let mut diagnostics = Vec::new();
    let result = parser.parse_design_file(&path, &mut diagnostics);
    match result {
        Ok((_, design_file)) => {
            if !diagnostics.is_empty() {
                show_diagnostics(&diagnostics, &SeverityMap::default());
                std::process::exit(1);
            }
            let result = VHDLFormatter::format_design_file(&design_file);
            println!("{result}");
            check_formatted_file(&path, &parser, design_file, &result);
            std::process::exit(0);
        }
        Err(err) => {
            println!("{err}");
            std::process::exit(1);
        }
    }
}

fn check_formatted_file(path: &Path, parser: &VHDLParser, design_file: DesignFile, result: &str) {
    let mut diagnostics: Vec<Diagnostic> = Vec::new();
    let new_file = parser.parse_design_source(&Source::inline(path, result), &mut diagnostics);
    if !diagnostics.is_empty() {
        println!("Formatting failed as it resulted in a syntactically incorrect file.");
        show_diagnostics(&diagnostics, &SeverityMap::default());
        std::process::exit(1);
    }
    for ((tokens_a, _), (tokens_b, _)) in zip(new_file.design_units, design_file.design_units) {
        for (a, b) in zip(tokens_a, tokens_b) {
            if !a.equal_format(&b) {
                println!("Token mismatch");
                println!("New Token={a:#?}");
                let contents = a.pos.source.contents();
                let a_line = contents.get_line(a.pos.range.start.line as usize).unwrap();
                println!("    {a_line}");
                println!("Old Token={b:#?}");
                let b_line = result.lines().nth(b.pos.range.start.line as usize).unwrap();
                println!("    {b_line}");
                break;
            }
        }
    }
}

fn parse_and_analyze_project(
    config_path: &str,
    num_threads: Option<usize>,
    libraries: Option<&String>,
) {
    rayon::ThreadPoolBuilder::new()
        .num_threads(num_threads.unwrap_or(0))
        .build_global()
        .unwrap();

    let mut msg_printer = MessagePrinter::default();
    let config = load_config(config_path, libraries, &mut msg_printer);

    let severity_map = *config.severities();
    let mut project = Project::from_config(config, &mut msg_printer);
    project.enable_all_linters();
    let diagnostics = project.analyse();

    show_diagnostics(&diagnostics, &severity_map);

    if diagnostics
        .iter()
        .any(|diag| severity_map[diag.code].is_some_and(|severity| severity == Severity::Error))
    {
        std::process::exit(1);
    } else {
        std::process::exit(0);
    }
}

/// Load the external configuration and the project configuration on top of it
fn load_config(
    config_path: &str,
    libraries: Option<&String>,
    messages: &mut dyn MessageHandler,
) -> Config {
    let mut config = Config::default();
    config.load_external_config(messages, libraries.cloned());
    let project_config = match Config::read_file_path(Path::new(&config_path)) {
        Ok(project_config) => project_config,
        Err(err) => {
            eprintln!("error: Failed to read config file '{config_path}': {err}");
            std::process::exit(2);
        }
    };
    config.append(&project_config, messages);
    config
}

/// Prints messages to stderr to keep stdout free for the report
struct StderrMessages;

impl MessageHandler for StderrMessages {
    fn push(&mut self, message: Message) {
        eprintln!("{message}");
    }
}

/// The result of `--why` for a folder
#[derive(serde::Serialize)]
struct FolderReport {
    path: String,
    analyzed: usize,
    excluded: usize,
    /// The files that are neither analyzed nor excluded
    unlisted: Vec<FileReport>,
}

#[derive(serde::Serialize)]
#[serde(untagged)]
enum WhyReport {
    File(FileReport),
    Folder(FolderReport),
}

#[derive(serde::Serialize)]
struct FilesReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    analyzed: Option<Vec<FileReport>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    excluded: Option<Vec<FileReport>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<Vec<WhyReport>>,
}

/// Report which files the config analyzes, excludes or does not list, without analyzing them
fn report_files(config_path: &str, libraries: Option<&String>, args: &FileArgs) -> ! {
    let config = load_config(config_path, libraries, &mut StderrMessages);
    let root = Path::new(config_path)
        .parent()
        .map(|parent| match parent.as_os_str().is_empty() {
            true => Path::new("."),
            false => parent,
        });
    let mut inventory = FileInventory::from_config(&config, root);
    // Loading the project reveals the files that are listed but cannot be read
    let project = Project::from_config(config, &mut StderrMessages);
    inventory.mark_load_failures(&project);

    let extensions = if args.ext.is_empty() {
        DEFAULT_EXTENSIONS.map(str::to_owned).to_vec()
    } else {
        args.ext.clone()
    };

    let mut all_analyzed = true;
    let why = args
        .why
        .iter()
        .map(|path| {
            if path.is_dir() {
                let reports = inventory.scan_dir(path, &extensions);
                let count = |pred: fn(&FileStatus) -> bool| {
                    reports.iter().filter(|r| pred(&r.status)).count()
                };
                let report = FolderReport {
                    path: path.to_string_lossy().into_owned(),
                    analyzed: count(FileStatus::is_analyzed),
                    excluded: count(FileStatus::is_excluded),
                    unlisted: reports
                        .iter()
                        .filter(|r| !r.status.is_analyzed() && !r.status.is_excluded())
                        .cloned()
                        .collect(),
                };
                all_analyzed &= report.unlisted.is_empty();
                WhyReport::Folder(report)
            } else {
                let report = inventory.status_of(path, &extensions);
                all_analyzed &= report.status.is_analyzed();
                WhyReport::File(report)
            }
        })
        .collect_vec();

    let report = FilesReport {
        analyzed: args.list_analyzed.then(|| inventory.analyzed().collect()),
        excluded: args.list_excluded.then(|| inventory.excluded().collect()),
        why: (!args.why.is_empty()).then_some(why),
    };

    if args.json {
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        print_files_report(&report, &extensions);
    }
    std::process::exit(if all_analyzed { 0 } else { 1 });
}

fn print_files_report(report: &FilesReport, extensions: &[String]) {
    if let Some(analyzed) = &report.analyzed {
        // Group by library; a file in several libraries is listed under each of them
        let mut by_library = std::collections::BTreeMap::<&str, Vec<String>>::new();
        for file in analyzed {
            let (libraries, failed) = match &file.status {
                FileStatus::Analyzed { libraries, .. } => (libraries, ""),
                FileStatus::LoadFailed { libraries } => (libraries, " (could not be read)"),
                _ => continue,
            };
            for hit in libraries {
                by_library.entry(&hit.library).or_default().push(format!(
                    "  {}{failed} (pattern '{}')",
                    file.path.display(),
                    hit.pattern
                ));
            }
        }
        for (library, files) in by_library {
            println!("library '{library}': {} analyzed", files.len());
            for file in files {
                println!("{file}");
            }
        }
        let failed = analyzed.iter().filter(|f| !f.status.is_analyzed()).count();
        println!("{} files analyzed", analyzed.len() - failed);
        if failed > 0 {
            println!("{failed} listed files could not be read");
        }
    }
    if let Some(excluded) = &report.excluded {
        for file in excluded {
            print!("{file}");
        }
        println!("{} files excluded", excluded.len());
    }
    for why in report.why.iter().flatten() {
        match why {
            WhyReport::File(file) => print!("{file}"),
            WhyReport::Folder(folder) => {
                println!(
                    "{}: {} analyzed, {} excluded, {} neither (files with extension {})",
                    folder.path,
                    folder.analyzed,
                    folder.excluded,
                    folder.unlisted.len(),
                    extensions.join(", ")
                );
                for file in folder.unlisted.iter() {
                    for line in file.to_string().lines() {
                        println!("  {line}");
                    }
                }
            }
        }
    }
}

/// Analysis runs in parallel, so diagnostics arrive in a different order on every run.
/// Sort them by file, then position, then code and message, so the printed output is the
/// same from run to run and can be compared or diffed.
fn in_output_order(diagnostics: &[Diagnostic]) -> Vec<&Diagnostic> {
    let mut sorted: Vec<&Diagnostic> = diagnostics.iter().collect();
    sorted.sort_by(|a, b| {
        a.pos
            .cmp(&b.pos)
            .then_with(|| <&'static str>::from(a.code).cmp(<&'static str>::from(b.code)))
            .then_with(|| a.message.cmp(&b.message))
    });
    sorted
}

fn show_diagnostics(diagnostics: &[Diagnostic], severity_map: &SeverityMap) {
    let diagnostics = in_output_order(diagnostics)
        .into_iter()
        .filter_map(|diag| diag.show(severity_map))
        .collect_vec();
    for str in &diagnostics {
        println!("{str}");
    }

    if !diagnostics.is_empty() {
        println!("Found {} diagnostics", diagnostics.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_errors(file_name: &str, contents: &str) -> Vec<Diagnostic> {
        let mut diagnostics = Vec::new();
        VHDLParser::new(VHDLStandard::default()).parse_design_source(
            &Source::inline(Path::new(file_name), contents),
            &mut diagnostics,
        );
        diagnostics
    }

    #[test]
    fn diagnostics_are_printed_by_file_then_position() {
        // One syntax error on each line, in two files.
        let mut diagnostics = parse_errors("b.vhd", "entity x is end entity y;\n");
        diagnostics.extend(parse_errors(
            "a.vhd",
            "entity x is end entity y;\nentity z is end entity w;\n",
        ));
        assert_eq!(diagnostics.len(), 3);
        // Reverse the order the analysis produced, as a parallel run may.
        diagnostics.reverse();
        let places: Vec<(String, u32)> = in_output_order(&diagnostics)
            .iter()
            .map(|d| {
                (
                    d.pos
                        .file_name()
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .into_owned(),
                    d.pos.range.start.line,
                )
            })
            .collect();
        assert_eq!(
            places,
            vec![
                ("a.vhd".to_string(), 0),
                ("a.vhd".to_string(), 1),
                ("b.vhd".to_string(), 0)
            ]
        );
    }
}
