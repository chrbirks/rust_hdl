// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Scores the debugger on cases whose answers it was not given.

use crate::case::Case;
use crate::locate::{locate, Options, Report};
use crate::sim::{RunOptions, Workspace};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
pub struct Cause {
    pub file: PathBuf,
    pub lines: Vec<u32>,
    /// Other places of the same cause (a fix spanning files).
    #[serde(default)]
    pub also: Vec<Place>,
    /// The fix needs every place of this cause; naming any one is a hit.
    #[serde(default)]
    #[allow(dead_code)]
    pub all_required: bool,
    /// Written after `[[cause]]` in TOML, a top-level key lands here.
    #[serde(default)]
    pub hidden_tests: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Place {
    pub file: PathBuf,
    pub lines: Vec<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Answer {
    pub kind: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub replay: bool,
    #[serde(default, rename = "cause")]
    pub causes: Vec<Cause>,
    #[serde(default)]
    pub hidden_tests: Option<PathBuf>,
}

/// A ranking from another method (baseline), one JSON file per case.
#[derive(Debug, Clone, Deserialize)]
pub struct Ranking {
    pub ranking: Vec<RankedLine>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RankedLine {
    pub file: PathBuf,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub id: String,
    pub kind: String,
    pub project: String,
    pub replay: bool,
    /// 1-based rank of the first right line; None if not ranked.
    pub rank: Option<usize>,
    pub sure: bool,
    pub fix_ok: Option<bool>,
    /// Traps: whether the tool avoided blaming the design with "sure".
    pub trap_ok: Option<bool>,
    pub baselines: BTreeMap<String, Option<usize>>,
    pub seconds: f64,
    pub error: Option<String>,
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || a.ends_with(b) || b.ends_with(a)
}

fn rank_of<'a>(lines: impl Iterator<Item = (&'a Path, u32)>, causes: &[Cause]) -> Option<usize> {
    lines
        .enumerate()
        .find(|(_, (f, l))| {
            causes.iter().any(|c| {
                (same_file(f, &c.file) && c.lines.contains(l))
                    || c.also
                        .iter()
                        .any(|p| same_file(f, &p.file) && p.lines.contains(l))
            })
        })
        .map(|(i, _)| i + 1)
}

/// Runs every test, the hidden ones included, with the top fix applied.
fn check_fix(case_dir: &Path, report: &Report, hidden: Option<&Path>) -> Result<Option<bool>> {
    let Some(fix) = report.candidates.first().and_then(|c| c.fixes.first()) else {
        return Ok(None);
    };
    let tmp = tempfile::tempdir()?;
    let copy = tmp.path().join("case");
    copy_tree(case_dir, &copy)?;
    std::fs::write(copy.join(&fix.file), &fix.patched)?;
    let mut case = Case::load(&copy)?;
    if let Some(h) = hidden {
        case.add_extra(h)?;
    }
    let ws = Workspace::create(&case, &tmp.path().join("work"))?;
    for t in &case.tests {
        if !ws.run(t, &RunOptions::default())?.passed {
            return Ok(Some(false));
        }
    }
    Ok(Some(true))
}

pub fn copy_tree(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_tree(&e.path(), &dst)?;
        } else {
            std::fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}

pub struct ScoreArgs {
    pub cases: PathBuf,
    pub answers: PathBuf,
    pub hidden_root: Option<PathBuf>,
    pub reports: PathBuf,
    pub baselines: Vec<(String, PathBuf)>,
    pub fresh: bool,
    pub only: Option<String>,
    pub opts: Options,
}

pub fn score_case(args: &ScoreArgs, id: &str) -> Row {
    let start = std::time::Instant::now();
    let mut row = Row {
        id: id.to_string(),
        kind: String::new(),
        project: String::new(),
        replay: false,
        rank: None,
        sure: false,
        fix_ok: None,
        trap_ok: None,
        baselines: BTreeMap::new(),
        seconds: 0.0,
        error: None,
    };
    let res = (|| -> Result<()> {
        let ans_path = args.answers.join(format!("{id}.toml"));
        let ans: Answer = toml::from_str(&std::fs::read_to_string(&ans_path)?)
            .with_context(|| format!("in {}", ans_path.display()))?;
        row.kind = ans.kind.clone();
        row.project = ans.project.clone();
        row.replay = ans.replay;
        for (name, dir) in &args.baselines {
            let r = std::fs::read_to_string(dir.join(format!("{id}.json")))
                .ok()
                .and_then(|t| serde_json::from_str::<Ranking>(&t).ok())
                .and_then(|r| {
                    rank_of(
                        r.ranking.iter().map(|l| (l.file.as_path(), l.line)),
                        &ans.causes,
                    )
                });
            row.baselines.insert(name.clone(), r);
        }
        let case_dir = args.cases.join(id);
        // The simplest ranking: lines driving the wrong signal, nearest first.
        let nearest = Case::load(&case_dir)
            .and_then(|c| crate::drivers::baseline(&c))
            .ok()
            .and_then(|r| {
                rank_of(
                    r.iter()
                        .map(|(f, l)| (f.strip_prefix(&case_dir).unwrap_or(f), *l)),
                    &ans.causes,
                )
            });
        row.baselines.insert("drivers".into(), nearest);
        let cached = args.reports.join(format!("{id}.json"));
        let report: Report = if !args.fresh && cached.exists() {
            serde_json::from_str(&std::fs::read_to_string(&cached)?)?
        } else {
            let case = Case::load(&case_dir)?;
            let r = locate(&case, &args.opts)?;
            std::fs::write(&cached, serde_json::to_string_pretty(&r)?)?;
            r
        };
        row.sure = report.sure;
        row.rank = rank_of(
            report.candidates.iter().map(|c| (c.file.as_path(), c.line)),
            &ans.causes,
        );
        if ans.kind == "trap" {
            row.trap_ok = Some(!report.sure);
        } else {
            let hidden = ans
                .hidden_tests
                .as_ref()
                .or_else(|| ans.causes.iter().find_map(|c| c.hidden_tests.as_ref()));
            let hidden = hidden.map(|h| {
                let root = args
                    .hidden_root
                    .clone()
                    .unwrap_or_else(|| args.answers.parent().unwrap().to_path_buf());
                root.join(h)
            });
            let hidden = hidden.filter(|h| h.exists());
            row.fix_ok = check_fix(&case_dir, &report, hidden.as_deref())?;
        }
        Ok(())
    })();
    if let Err(e) = res {
        row.error = Some(format!("{e:#}"));
    }
    row.seconds = start.elapsed().as_secs_f64();
    row
}

pub fn case_ids(args: &ScoreArgs) -> Result<Vec<String>> {
    let mut ids: Vec<String> = std::fs::read_dir(&args.cases)?
        .filter_map(|e| e.ok())
        .filter(|e| e.path().join("case.toml").exists())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|id| args.answers.join(format!("{id}.toml")).exists())
        .filter(|id| args.only.as_ref().is_none_or(|o| id.contains(o.as_str())))
        .collect();
    ids.sort();
    Ok(ids)
}

#[derive(Debug, Default, Serialize)]
pub struct Totals {
    pub n: usize,
    pub top1: usize,
    pub top5: usize,
    pub fix: usize,
    pub sure: usize,
    pub sure_right: usize,
    pub projects: usize,
    pub errors: usize,
}

impl Totals {
    fn of<'a>(rows: impl Iterator<Item = &'a Row>) -> Totals {
        let mut t = Totals::default();
        let mut projects = BTreeSet::new();
        for r in rows {
            t.n += 1;
            projects.insert(r.project.clone());
            t.top1 += usize::from(r.rank == Some(1));
            t.top5 += usize::from(r.rank.is_some_and(|k| k <= 5));
            t.fix += usize::from(r.fix_ok == Some(true));
            t.sure += usize::from(r.sure);
            t.sure_right += usize::from(r.sure && r.rank == Some(1));
            t.errors += usize::from(r.error.is_some());
        }
        t.projects = projects.len();
        t
    }

    fn pct(a: usize, b: usize) -> f64 {
        if b == 0 {
            0.0
        } else {
            100.0 * a as f64 / b as f64
        }
    }

    fn line(&self, name: &str) -> String {
        format!(
            "{name:<22} n={:<4} top1 {:5.1}%  top5 {:5.1}%  fix {:5.1}%  sure {} (right {:5.1}%)  projects {}  errors {}",
            self.n,
            Self::pct(self.top1, self.n),
            Self::pct(self.top5, self.n),
            Self::pct(self.fix, self.n),
            self.sure,
            Self::pct(self.sure_right, self.sure),
            self.projects,
            self.errors
        )
    }
}

fn baseline_top1<'a>(rows: impl Iterator<Item = &'a Row>, name: &str) -> usize {
    rows.filter(|r| r.baselines.get(name).copied().flatten() == Some(1))
        .count()
}

/// Prints the table and totals; returns whether every target is met.
pub fn summarise(rows: &[Row], baselines: &[String]) -> bool {
    println!(
        "{:<18} {:<7} {:<10} {:>4} {:>5} {:>6} {:>6} baselines / error",
        "case", "kind", "project", "rank", "sure", "fix", "secs"
    );
    for r in rows {
        let b: Vec<String> = r
            .baselines
            .iter()
            .map(|(k, v)| format!("{k}={}", v.map_or("-".into(), |x| x.to_string())))
            .collect();
        println!(
            "{:<18} {:<7} {:<10} {:>4} {:>5} {:>6} {:>6.0} {}{}",
            r.id,
            r.kind,
            r.project,
            r.rank.map_or("-".into(), |x| x.to_string()),
            if r.sure { "sure" } else { "" },
            match (r.fix_ok, r.trap_ok) {
                (Some(true), _) => "ok",
                (Some(false), _) => "bad",
                (_, Some(true)) => "trapok",
                (_, Some(false)) => "TRAP!",
                _ => "-",
            },
            r.seconds,
            b.join(" "),
            r.error
                .as_ref()
                .map(|e| format!(" ERROR {}", e.lines().next().unwrap_or("")))
                .unwrap_or_default()
        );
    }
    let real = || rows.iter().filter(|r| r.kind == "real");
    let seeded_sim = || rows.iter().filter(|r| r.kind == "seeded" && !r.replay);
    let seeded_rep = || rows.iter().filter(|r| r.kind == "seeded" && r.replay);
    let traps = || rows.iter().filter(|r| r.kind == "trap");
    let tr = Totals::of(real());
    println!();
    println!("{}", tr.line("real (headline)"));
    println!("{}", Totals::of(seeded_sim()).line("seeded, simulation"));
    println!("{}", Totals::of(seeded_rep()).line("seeded, replay"));
    let trap_bad = traps().filter(|r| r.trap_ok == Some(false)).count();
    println!(
        "traps                  n={:<4} blamed the design with 'sure': {trap_bad}",
        traps().count()
    );
    let mut ok = tr.n >= 40
        && tr.projects >= 5
        && tr.top1 * 100 >= 60 * tr.n
        && tr.top5 * 100 >= 85 * tr.n
        && tr.fix * 100 >= 50 * tr.n
        && tr.sure_right * 100 >= 95 * tr.sure
        && trap_bad == 0;
    let mut names = vec!["drivers".to_string()];
    names.extend(baselines.iter().cloned());
    for b in &names {
        let bt = baseline_top1(real(), b);
        println!(
            "baseline {b:<13} real top1 {:5.1}% (tool {:5.1}%)",
            Totals::pct(bt, tr.n),
            Totals::pct(tr.top1, tr.n)
        );
        ok &= tr.top1 > bt;
    }
    if baselines.is_empty() {
        println!("no plain-Claude baseline given: that comparison is not checked");
        ok = false;
    }
    println!(
        "\nresult: {}",
        if ok {
            "all targets met"
        } else {
            "targets NOT met"
        }
    );
    ok
}
