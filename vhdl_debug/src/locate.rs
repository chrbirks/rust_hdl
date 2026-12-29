// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Finds the line that caused a failing test, and a tested fix.
//!
//! 1. Run every test with line coverage; rank lines run by the failing test
//!    with Ochiai (lines run mostly by failing tests rank high).
//! 2. For the best lines, try small edits in a copy. An edit that makes the
//!    failing test pass and keeps the other tests passing is a candidate
//!    fix and puts its line first. An edit that changes how the test fails
//!    shows the line can influence the failure.

use crate::case::{Case, Role, Simulator, Test};
use crate::coverage::{ochiai, LineHits};
use crate::drivers;
use crate::llm;
use crate::mutate::{mutants, secondary_unit, Mutant};
use crate::sim::{Outcome, RunOptions, Workspace};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Options {
    pub workers: usize,
    /// Number of top-ranked lines to try edits on.
    pub lines: usize,
    /// Upper limit of edits tried in total.
    pub mutants: usize,
    pub time_budget: Duration,
    pub work_dir: Option<PathBuf>,
    pub verbose: bool,
    /// Ask Claude for suspects and patches (patches are tested like edits).
    pub llm: bool,
    pub llm_model: Option<String>,
    /// Run the Claude step as an agent with tools in a copy of the case.
    pub llm_agent: bool,
    /// Independent Claude answers to merge.
    pub llm_runs: usize,
    /// Directories hidden from the agent.
    pub hide: Vec<PathBuf>,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            workers: std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 4)),
            lines: 40,
            mutants: 3000,
            time_budget: Duration::from_secs(900),
            work_dir: None,
            verbose: false,
            llm: false,
            llm_model: None,
            llm_agent: false,
            llm_runs: 1,
            hide: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Fix {
    pub what: String,
    pub family: String,
    pub diff: String,
    /// Passing tests still passing with the fix, and their number.
    pub kept: usize,
    pub of: usize,
    /// File as written in the case, and its full text with the fix.
    pub file: PathBuf,
    pub patched: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candidate {
    pub file: PathBuf,
    pub line: u32,
    pub text: String,
    pub score: f64,
    pub ochiai: f64,
    /// Edits tried on this line, and how many changed the failure.
    pub tried: usize,
    pub influenced: usize,
    pub fixes: Vec<Fix>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub case: String,
    pub failing_test: String,
    /// The failure as the simulator reported it.
    pub failure: String,
    pub reproduced: bool,
    pub sure: bool,
    pub verdict: String,
    pub candidates: Vec<Candidate>,
    pub notes: Vec<String>,
    pub mutants_tried: usize,
    pub seconds: f64,
}

/// First error line of a simulator log, without the time stamp noise.
pub fn failure_signature(log: &str) -> String {
    let mut sig = String::new();
    for l in log.lines() {
        let low = l.to_lowercase();
        let is_err = low.contains("** error")
            || low.contains("** failure")
            || low.contains("** fatal")
            || low.contains("(assertion error)")
            || low.contains("(assertion failure)")
            || low.contains("error -")
            || low.contains("failure -")
            || low.contains(" - error ")
            || (low.contains("error") && low.contains("check"));
        if is_err {
            sig = l.trim().to_string();
            break;
        }
    }
    if sig.is_empty() {
        sig = log
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
    }
    sig
}

struct Pool {
    workers: Mutex<Vec<Workspace>>,
}

pub fn locate(case: &Case, opts: &Options) -> Result<Report> {
    let start = Instant::now();
    let tmp = tempfile::Builder::new().prefix("vhdl-debug-").tempdir()?;
    let base_dir = opts
        .work_dir
        .clone()
        .unwrap_or_else(|| tmp.path().to_path_buf());
    let ws = Workspace::create(case, &base_dir.join("base"))?;
    let failing = case.failing_test().context("case has no failing test")?;
    let mut notes = Vec::new();

    // 1. Coverage of every test.
    let cover = RunOptions {
        cover: true,
        ..Default::default()
    };
    let fail_run = ws.run(failing, &cover)?;
    let failure = failure_signature(&fail_run.log);
    if fail_run.passed {
        notes.push(format!(
            "The failing test {} passes here: the failure does not reproduce with {:?}.",
            failing.name, ws.sim
        ));
        return Ok(Report {
            case: case.id.clone(),
            failing_test: failing.name.clone(),
            failure,
            reproduced: false,
            sure: false,
            verdict: "not reproduced".into(),
            candidates: vec![],
            notes,
            mutants_tried: 0,
            seconds: start.elapsed().as_secs_f64(),
        });
    }
    let other_sim = cross_check(case, failing, &base_dir.join("other"));
    match &other_sim {
        Some(true) => notes.push(format!(
            "The failing test passes in {:?}: the simulators disagree. The cause may be the \
             simulator, its setup, or code whose meaning differs between them (uninitialised \
             values, races between processes), so nothing is called sure.",
            other(case.simulator)
        )),
        Some(false) => {}
        None => notes.push(format!(
            "Could not cross-check in {:?} (it does not compile or run this case there).",
            other(case.simulator)
        )),
    }
    let base_time = fail_run.elapsed;
    let fail_hits = read_hits(&fail_run, &case.root)?;
    let mut pass_hits = Vec::new();
    let mut passing: Vec<&Test> = Vec::new();
    for t in case.passing_tests() {
        let r = ws.run(t, &cover)?;
        if r.passed {
            pass_hits.push(read_hits(&r, &case.root)?);
            passing.push(t);
        } else {
            notes.push(format!("Test {} was expected to pass but fails.", t.name));
        }
    }

    // 2. Rank lines of design files run by the failing test.
    let design: BTreeSet<PathBuf> = case
        .files
        .iter()
        .filter(|f| f.role == Role::Design)
        .map(|f| f.path.clone())
        .collect();
    let scores = ochiai(std::slice::from_ref(&fail_hits), &pass_hits);
    let mut ranked: Vec<((PathBuf, u32), f64)> = scores
        .into_iter()
        .filter(|((f, _), s)| *s > 0.0 && design.contains(f))
        .collect();
    // NVC leaves package subprograms out of coverage: rank such files from the
    // failure's stack trace instead.
    let covered: BTreeSet<&PathBuf> = fail_hits.hits.keys().map(|(f, _)| f).collect();
    for (l, s) in uncovered_lines(&design, &covered, &fail_run.log)? {
        if !ranked.iter().any(|(r, _)| *r == l) {
            ranked.push((l, s));
        }
    }
    let hits_of = |l: &(PathBuf, u32)| fail_hits.hits.get(l).copied().unwrap_or(0);
    // Ties: fewer executions first (rarely run code is more often the cause).
    // Data-flow distance from the wrong signal breaks ties and nudges the score.
    let wrong = drivers::wrong_signals(case, &fail_run.log);
    let dist = drivers::distances(case, &wrong).unwrap_or_default();
    let near = |l: &(PathBuf, u32)| dist.get(l).map_or(0.0, |d| 0.3 / (1.0 + *d as f64));
    for (l, s) in &mut ranked {
        *s += near(l);
    }
    ranked.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap()
            .then(hits_of(&a.0).cmp(&hits_of(&b.0)))
    });

    // 3. Try edits on the best lines.
    let sources: BTreeMap<PathBuf, Vec<u8>> = design
        .iter()
        .map(|p| Ok((p.clone(), std::fs::read(p)?)))
        .collect::<Result<_>>()?;
    let mut jobs: Vec<(PathBuf, Mutant)> = Vec::new();
    for ((file, line), _) in ranked.iter().take(opts.lines) {
        let lines = [*line].into_iter().collect();
        for m in mutants(&sources[file], &lines) {
            jobs.push((file.clone(), m));
        }
    }
    // Spread the budget: interleave lines so every top line gets some edits.
    jobs = interleave(jobs, &ranked);
    jobs.truncate(opts.mutants);

    let pool = Pool {
        workers: Mutex::new(
            (0..opts.workers)
                .map(|i| ws.duplicate(&base_dir.join(format!("w{i}"))))
                .collect::<Result<_>>()?,
        ),
    };
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<(usize, Trial)>> = Mutex::new(Vec::new());
    let deadline = start + opts.time_budget;
    let timeout = base_time * 4 + Duration::from_secs(5);
    std::thread::scope(|s| {
        for _ in 0..opts.workers {
            s.spawn(|| {
                let mut w = pool.workers.lock().unwrap().pop().unwrap();
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    if i >= jobs.len() || Instant::now() > deadline {
                        break;
                    }
                    let (file, m) = &jobs[i];
                    let t = try_mutant(
                        case,
                        &mut w,
                        file,
                        &sources[file],
                        m,
                        failing,
                        &passing,
                        &failure,
                        timeout,
                    );
                    if opts.verbose {
                        eprintln!(
                            "[{i}/{}] {}:{} {} -> {:?}",
                            jobs.len(),
                            case.rel(file).display(),
                            m.line,
                            m.what,
                            t
                        );
                    }
                    results.lock().unwrap().push((i, t));
                }
                pool.workers.lock().unwrap().push(w);
            });
        }
    });
    let results = results.into_inner().unwrap();
    let tried = results.len();

    // 4. Combine.
    let mut cands: BTreeMap<(PathBuf, u32), Candidate> = BTreeMap::new();
    for ((file, line), s) in &ranked {
        cands.insert(
            (file.clone(), *line),
            Candidate {
                file: case.rel(file).to_path_buf(),
                line: *line,
                text: line_text(&sources[file], *line),
                score: *s,
                ochiai: *s,
                tried: 0,
                influenced: 0,
                fixes: vec![],
            },
        );
    }
    for (i, t) in &results {
        let (file, m) = &jobs[*i];
        let Some(c) = cands.get_mut(&(file.clone(), m.line)) else {
            continue;
        };
        match t {
            Trial::NoCompile => continue,
            Trial::Same => c.tried += 1,
            Trial::Changed => {
                c.tried += 1;
                c.influenced += 1
            }
            Trial::Fixed { kept, of } => {
                c.tried += 1;
                c.influenced += 1;
                c.fixes.push(Fix {
                    what: m.what.clone(),
                    family: m.family.to_string(),
                    diff: diff(case.rel(file), &sources[file], &m.apply(&sources[file])),
                    kept: *kept,
                    of: *of,
                    file: case.rel(file).to_path_buf(),
                    patched: String::from_utf8_lossy(&m.apply(&sources[file])).into_owned(),
                });
            }
        }
    }
    let mut llm_rank: BTreeMap<(PathBuf, u32), usize> = BTreeMap::new();
    if opts.llm {
        let mut by_score: Vec<&Candidate> = cands.values().collect();
        by_score.sort_by(|a, b| {
            let fa = !a.fixes.is_empty() as u8;
            let fb = !b.fixes.is_empty() as u8;
            fb.cmp(&fa).then(b.ochiai.partial_cmp(&a.ochiai).unwrap())
        });
        let ev = llm::Evidence {
            failure_log: &fail_run.log,
            lines: by_score
                .iter()
                .map(|c| {
                    (
                        case.root.join(&c.file),
                        c.line,
                        c.ochiai,
                        c.tried,
                        c.influenced,
                        c.fixes
                            .first()
                            .map(|f| format!("{} (keeps {}/{})", f.what, f.kept, f.of)),
                    )
                })
                .collect(),
            notes: &notes,
        };
        let mut feedback = String::new();
        for round in 0..2 {
            let asked = llm::prompt(case, &ev).and_then(|mut p| {
                if !feedback.is_empty() {
                    p.push_str("\nYour earlier patches were run:\n");
                    p.push_str(&feedback);
                    p.push_str("Propose different patches, using what these results show.\n");
                }
                let one = |k: usize| -> Result<llm::Answer> {
                    if opts.llm_agent && round == 0 {
                        let dir = base_dir.join(format!("agent{k}"));
                        crate::score::copy_tree(&case.root, &dir.join("case"))?;
                        let exe = std::env::current_exe()?;
                        let p = llm::agent_preamble(&exe) + &p;
                        llm::ask_agent(&p, opts.llm_model.as_deref(), &dir, &opts.hide, 900)
                    } else {
                        llm::ask(&p, opts.llm_model.as_deref())
                    }
                };
                // Several independent answers, merged by vote, are steadier than one.
                let n = if round == 0 { opts.llm_runs.max(1) } else { 1 };
                let answers: Vec<Result<llm::Answer>> = std::thread::scope(|s| {
                    let hs: Vec<_> = (0..n).map(|k| s.spawn(move || one(k))).collect();
                    hs.into_iter().map(|h| h.join().unwrap()).collect()
                });
                let ok: Vec<llm::Answer> = answers
                    .iter()
                    .filter_map(|a| a.as_ref().ok().cloned())
                    .collect();
                if ok.is_empty() {
                    return answers.into_iter().next().unwrap();
                }
                Ok(llm::merge(ok))
            });
            let mut full = false;
            match asked {
                Err(e) => {
                    notes.push(format!("Claude step failed: {e:#}"));
                    break;
                }
                Ok(ans) => {
                    for (i, s) in ans.suspects.iter().enumerate() {
                        if let Some(f) = llm::resolve(case, &s.file) {
                            llm_rank.entry((f, s.line)).or_insert(i + 10 * round);
                        }
                    }
                    let mut w = pool.workers.lock().unwrap().pop().unwrap();
                    for p in &ans.patches {
                        let Some(file) = llm::resolve(case, &p.file) else {
                            continue;
                        };
                        let Some(src) = sources.get(&file) else {
                            continue;
                        };
                        let Some(m) = llm::to_mutant(&String::from_utf8_lossy(src), p) else {
                            feedback.push_str(&format!(
                                "- `{}`: `old` text not found exactly once\n",
                                p.old.trim()
                            ));
                            continue;
                        };
                        let t = try_mutant(
                            case, &mut w, &file, src, &m, failing, &passing, &failure, timeout,
                        );
                        if opts.verbose {
                            eprintln!(
                                "[llm] {}:{} {} -> {t:?}",
                                case.rel(&file).display(),
                                m.line,
                                m.what
                            );
                        }
                        let c = cands
                            .entry((file.clone(), m.line))
                            .or_insert_with(|| Candidate {
                                file: case.rel(&file).to_path_buf(),
                                line: m.line,
                                text: line_text(src, m.line),
                                score: 0.0,
                                ochiai: 0.0,
                                tried: 0,
                                influenced: 0,
                                fixes: vec![],
                            });
                        feedback.push_str(&format!(
                            "- {}:{} `{}` -> {}\n",
                            case.rel(&file).display(),
                            m.line,
                            p.new.trim(),
                            match &t {
                                Trial::NoCompile => "does not compile".to_string(),
                                Trial::Same => "the failing test still fails the same way".into(),
                                Trial::Changed =>
                                    "the failing test still fails, differently".into(),
                                Trial::Fixed { kept, of } if kept == of =>
                                    "every test passes".into(),
                                Trial::Fixed { kept, of } => format!(
                                    "the failing test passes but {} of {of} other tests fail",
                                    of - kept
                                ),
                            }
                        ));
                        if let Trial::Fixed { kept, of } = t {
                            full |= kept == of;
                            c.fixes.push(Fix {
                                what: m.what.clone(),
                                family: m.family.to_string(),
                                diff: diff(case.rel(&file), src, &m.apply(src)),
                                kept,
                                of,
                                file: case.rel(&file).to_path_buf(),
                                patched: String::from_utf8_lossy(&m.apply(src)).into_owned(),
                            });
                        }
                    }
                    pool.workers.lock().unwrap().push(w);
                }
            }
            if full {
                break;
            }
        }
    }
    let mut candidates: Vec<Candidate> = cands.into_values().collect();
    for c in &mut candidates {
        let full_fix = c.fixes.iter().any(|f| f.kept == f.of);
        let any_fix = !c.fixes.is_empty();
        let influence = if c.tried > 0 {
            c.influenced as f64 / c.tried as f64
        } else {
            0.0
        };
        let llm_bonus = llm_rank
            .get(&(case.root.join(&c.file), c.line))
            .map_or(0.0, |&i| 3.0 * (1.0 - i as f64 / 10.0).max(0.1));
        c.score = c.ochiai
            + llm_bonus
            + if full_fix {
                10.0
            } else if any_fix {
                5.0
            } else {
                influence
            };
        c.fixes
            .sort_by_key(|f| (f.of - f.kept, family_rank(&f.family)));
    }
    candidates.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());

    let full: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.fixes.iter().any(|f| f.kept == f.of))
        .collect();
    // Sure needs a small fix: a rewrite that passes is a workaround as often as not.
    // An added statement could often go elsewhere, so it must change a line too.
    let small = |c: &&Candidate| {
        c.fixes
            .iter()
            .any(|f| f.kept == f.of && changed_lines(&f.diff) <= 3 && removed_lines(&f.diff) > 0)
    };
    // A different line whose edit nearly fixes it too makes the answer unsure.
    let rival = |c: &Candidate| {
        c.fixes
            .iter()
            .any(|f| f.of > 0 && f.kept * 20 >= f.of * 19 && f.kept < f.of)
    };
    let sure = full.len() == 1
        && full.iter().all(small)
        && !candidates
            .iter()
            .any(|c| !std::ptr::eq(c, full[0]) && rival(c))
        && !passing.is_empty()
        && other_sim != Some(true);
    let verdict = if full.is_empty() {
        "cause ranked, no tested fix".to_string()
    } else if sure {
        "sure: one line has a fix that passes every test".to_string()
    } else {
        format!("{} lines have fixes that pass every test", full.len())
    };
    if passing.is_empty() {
        notes.push(
            "No passing tests: fixes are checked against the failing test only, so none is 'sure'."
                .into(),
        );
    }
    Ok(Report {
        case: case.id.clone(),
        failing_test: failing.name.clone(),
        failure,
        reproduced: true,
        sure,
        verdict,
        candidates,
        notes,
        mutants_tried: tried,
        seconds: start.elapsed().as_secs_f64(),
    })
}

/// `file:line` places in a simulator log, in order, deduplicated.
fn log_places(log: &str, files: &BTreeSet<PathBuf>) -> Vec<(PathBuf, u32)> {
    let re = regex::Regex::new(r"([^\s:>]+\.vhdl?):(\d+)").unwrap();
    let mut out = Vec::new();
    for c in re.captures_iter(log) {
        let name = Path::new(&c[1]);
        let Some(f) = files
            .iter()
            .find(|f| f.ends_with(name) || name.ends_with(f))
        else {
            continue;
        };
        let l = (f.clone(), c[2].parse().unwrap_or(0));
        if l.1 > 0 && !out.contains(&l) {
            out.push(l);
        }
    }
    out
}

/// Scores for statement lines of design files without coverage: stack trace
/// lines first, then lines near them, then the rest of those files.
fn uncovered_lines(
    design: &BTreeSet<PathBuf>,
    covered: &BTreeSet<&PathBuf>,
    log: &str,
) -> Result<Vec<((PathBuf, u32), f64)>> {
    let files: BTreeSet<PathBuf> = design
        .iter()
        .filter(|f| !covered.contains(f))
        .cloned()
        .collect();
    let places = log_places(log, &files);
    let mut out = Vec::new();
    for f in &files {
        let src = std::fs::read(f)?;
        let mut lines: Vec<u32> = crate::tokens::tokenize(&src)
            .iter()
            .filter(|t| !matches!(t.text.as_str(), "end" | "begin" | "else" | ";" | ")"))
            .map(|t| t.line)
            .collect();
        lines.dedup();
        for l in lines {
            let mut s: f64 = 0.02;
            for (i, (pf, pl)) in places.iter().enumerate() {
                if pf != f {
                    continue;
                }
                let d = pl.abs_diff(l) as f64;
                let w = 0.9 / (1.0 + i as f64);
                s = s.max(if d == 0.0 {
                    w
                } else {
                    w * 0.6 / (1.0 + d / 4.0)
                });
            }
            out.push(((f.clone(), l), s));
        }
    }
    Ok(out)
}

fn other(s: Simulator) -> Simulator {
    match s {
        Simulator::Nvc => Simulator::Ghdl,
        Simulator::Ghdl => Simulator::Nvc,
    }
}

/// Runs the failing test in the other simulator: `Some(true)` if it passes there.
fn cross_check(case: &Case, failing: &Test, dir: &Path) -> Option<bool> {
    let mut c = case.clone();
    c.simulator = other(case.simulator);
    let ws = Workspace::create(&c, dir).ok()?;
    let r = ws.run(failing, &RunOptions::default()).ok()?;
    // A crash or a missing feature is not a disagreement.
    if !r.passed && failure_signature(&r.log).to_lowercase().contains("fatal") {
        return None;
    }
    Some(r.passed)
}

fn family_rank(f: &str) -> u8 {
    match f {
        "operator" | "constant" => 0,
        "name" | "negation" => 1,
        "condition" | "guard" => 2,
        _ => 3,
    }
}

fn interleave(
    jobs: Vec<(PathBuf, Mutant)>,
    ranked: &[((PathBuf, u32), f64)],
) -> Vec<(PathBuf, Mutant)> {
    let mut per_line: BTreeMap<(PathBuf, u32), Vec<(PathBuf, Mutant)>> = BTreeMap::new();
    for j in jobs {
        per_line.entry((j.0.clone(), j.1.line)).or_default().push(j);
    }
    for v in per_line.values_mut() {
        v.sort_by_key(|(_, m)| family_rank(m.family));
        v.reverse();
    }
    let order: Vec<(PathBuf, u32)> = ranked.iter().map(|(l, _)| l.clone()).collect();
    let mut out = Vec::new();
    loop {
        let mut any = false;
        for l in &order {
            if let Some(v) = per_line.get_mut(l) {
                // Two per line per round keeps the best lines ahead.
                for _ in 0..2 {
                    if let Some(j) = v.pop() {
                        out.push(j);
                        any = true;
                    }
                }
            }
        }
        if !any {
            break;
        }
    }
    out
}

#[derive(Debug)]
enum Trial {
    NoCompile,
    Same,
    Changed,
    Fixed { kept: usize, of: usize },
}

#[allow(clippy::too_many_arguments)]
fn try_mutant(
    case: &Case,
    w: &mut Workspace,
    file: &Path,
    src: &[u8],
    m: &Mutant,
    failing: &Test,
    passing: &[&Test],
    failure: &str,
    timeout: Duration,
) -> Trial {
    let Some(idx) = case.files.iter().position(|f| f.path == file) else {
        return Trial::NoCompile;
    };
    let sf = &case.files[idx];
    let dir = w.dir.join("mut");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join(file.file_name().unwrap());
    // Restores the workspace to the original sources.
    let restore: Box<dyn Fn(&Workspace) + '_> = match secondary_unit(src, &m.edits) {
        Some((new, orig)) => {
            if std::fs::write(&path, new).is_err() || w.analyse(sf, &path).is_err() {
                let _ = std::fs::write(&path, &orig);
                let _ = w.analyse(sf, &path);
                return Trial::NoCompile;
            }
            let path = path.clone();
            Box::new(move |w: &Workspace| {
                let _ = std::fs::write(&path, &orig);
                let _ = w.analyse(sf, &path);
            })
        }
        None => {
            // A primary unit changed: everything after it must be analysed again.
            let later = &case.files[idx + 1..];
            let all_later = move |w: &Workspace| {
                for f in later {
                    let _ = w.analyse(f, &f.path);
                }
            };
            if std::fs::write(&path, m.apply(src)).is_err() || w.analyse(sf, &path).is_err() {
                let _ = w.analyse(sf, file);
                return Trial::NoCompile;
            }
            all_later(w);
            Box::new(move |w: &Workspace| {
                let _ = w.analyse(sf, file);
                all_later(w);
            })
        }
    };
    let opts = RunOptions {
        timeout: Some(timeout),
        ..Default::default()
    };
    let res = (|| -> Result<Trial> {
        let r = w.run(failing, &opts)?;
        if !r.passed {
            let sig = failure_signature(&r.log);
            if std::env::var_os("VHDL_DEBUG_LOG").is_some() {
                eprintln!("--- {}\n{}", m.what, r.log);
            }
            return Ok(if sig == failure && !r.timed_out {
                Trial::Same
            } else {
                Trial::Changed
            });
        }
        let mut kept = 0;
        for t in passing {
            if w.run(t, &opts)?.passed {
                kept += 1;
            }
        }
        Ok(Trial::Fixed {
            kept,
            of: passing.len(),
        })
    })();
    restore(w);
    res.unwrap_or(Trial::NoCompile)
}

fn read_hits(o: &Outcome, base: &Path) -> Result<LineHits> {
    match &o.coverage {
        Some(x) => LineHits::parse(x, base),
        None => Ok(LineHits::default()),
    }
}

fn diff_count(diff: &str, c: char, skip: &str) -> usize {
    diff.lines()
        .filter(|l| l.starts_with(c) && !l.starts_with(skip))
        .count()
}

/// Lines a unified diff changes: the larger of removed and added.
fn changed_lines(diff: &str) -> usize {
    diff_count(diff, '-', "---").max(diff_count(diff, '+', "+++"))
}

fn removed_lines(diff: &str) -> usize {
    diff_count(diff, '-', "---")
}

pub fn line_text(src: &[u8], line: u32) -> String {
    String::from_utf8_lossy(src)
        .lines()
        .nth(line as usize - 1)
        .unwrap_or("")
        .trim()
        .to_string()
}

/// Minimal unified diff of a single-region change.
pub fn diff(name: &Path, a: &[u8], b: &[u8]) -> String {
    let a = String::from_utf8_lossy(a);
    let b = String::from_utf8_lossy(b);
    let la: Vec<&str> = a.lines().collect();
    let lb: Vec<&str> = b.lines().collect();
    let pre = la.iter().zip(&lb).take_while(|(x, y)| x == y).count();
    let post = la
        .iter()
        .rev()
        .zip(lb.iter().rev())
        .take_while(|(x, y)| x == y)
        .count()
        .min(la.len() - pre)
        .min(lb.len() - pre);
    let mut out = format!(
        "--- a/{0}\n+++ b/{0}\n@@ -{1},{2} +{1},{3} @@\n",
        name.display(),
        pre + 1,
        la.len() - pre - post,
        lb.len() - pre - post
    );
    for l in &la[pre..la.len() - post] {
        out.push_str(&format!("-{l}\n"));
    }
    for l in &lb[pre..lb.len() - post] {
        out.push_str(&format!("+{l}\n"));
    }
    out
}
