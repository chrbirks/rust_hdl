// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Optional: asks Claude (through the `claude` CLI) for suspect lines and
//! patches, either in one prompt without tools or as an agent working in a
//! copy of the case. Patches count only after they pass in simulation.

use crate::case::{Case, Role};
use crate::mutate::{Edit, Mutant};
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Deserialize)]
pub struct Suspect {
    pub file: PathBuf,
    pub line: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Patch {
    pub file: PathBuf,
    pub old: String,
    pub new: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Answer {
    pub suspects: Vec<Suspect>,
    pub patches: Vec<Patch>,
}

/// Merges answers: suspects by summed rank votes, every distinct patch kept.
pub fn merge(answers: Vec<Answer>) -> Answer {
    let mut votes: Vec<(Suspect, f64)> = Vec::new();
    let mut patches: Vec<Patch> = Vec::new();
    for a in answers {
        for (i, s) in a.suspects.into_iter().enumerate() {
            let w = 1.0 / (1.0 + i as f64);
            match votes
                .iter_mut()
                .find(|(v, _)| v.line == s.line && v.file == s.file)
            {
                Some((_, t)) => *t += w,
                None => votes.push((s, w)),
            }
        }
        for p in a.patches {
            if !patches.iter().any(|q| q.old == p.old && q.new == p.new) {
                patches.push(p);
            }
        }
    }
    votes.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());
    Answer {
        suspects: votes.into_iter().map(|(s, _)| s).collect(),
        patches,
    }
}

/// What the deterministic stages found, given to the model as evidence.
pub struct Evidence<'a> {
    pub failure_log: &'a str,
    /// (file, line, ochiai, edits tried, edits that changed the failure, best partial fix)
    pub lines: Vec<(PathBuf, u32, f64, usize, usize, Option<String>)>,
    pub notes: &'a [String],
}

const SCHEMA: &str = r#"{"type":"object","properties":{"suspects":{"type":"array","items":{"type":"object","properties":{"file":{"type":"string"},"line":{"type":"integer"},"why":{"type":"string"}},"required":["file","line"]}},"patches":{"type":"array","items":{"type":"object","properties":{"file":{"type":"string"},"old":{"type":"string"},"new":{"type":"string"},"why":{"type":"string"}},"required":["file","old","new"]}}},"required":["suspects","patches"]}"#;

const MAX_SOURCE: usize = 120_000;

fn numbered(src: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    for (i, l) in src.lines().enumerate().skip(from).take(to - from) {
        let _ = writeln!(out, "{:>5}: {l}", i + 1);
    }
    out
}

pub fn prompt(case: &Case, ev: &Evidence) -> Result<String> {
    let mut p = String::new();
    p.push_str(
        "A VHDL testbench fails. Find the design line that causes the failure and propose \
         small patches that fix the design (not the testbench). Each patch is checked by \
         re-running the failing test and every other test of the design; patches that only \
         silence the check, or break other tests, are rejected. Give suspects best first \
         (at most 10, file paths exactly as shown, 1-based line numbers of the cause, \
         not of where the error surfaces) and up to 6 patches; `old` must be text that \
         occurs exactly once in that file, copied exactly, and `new` its replacement. \
         If the design looks right and the test, generics, or setup look wrong, say so \
         by giving no patches and suspects in the testbench.\n\n",
    );
    if let Some(d) = &case.description {
        let _ = writeln!(p, "Reported symptom: {d}\n");
    }
    let tail: Vec<&str> = ev.failure_log.lines().rev().take(40).collect();
    let _ = writeln!(
        p,
        "Failing test log (last lines):\n```\n{}\n```\n",
        tail.into_iter().rev().collect::<Vec<_>>().join("\n")
    );
    for n in ev.notes {
        let _ = writeln!(p, "Note: {n}");
    }
    p.push_str("\nEvidence from coverage and trial edits (ochiai: high = run mostly by the failing test; changed: share of single-token edits that changed the failure):\n");
    for (f, l, s, tried, changed, fix) in ev.lines.iter().take(30) {
        let _ = writeln!(
            p,
            "  {}:{l} ochiai {s:.2} changed {changed}/{tried}{}",
            case.rel(f).display(),
            fix.as_ref()
                .map(|x| format!(" partial fix: {x}"))
                .unwrap_or_default()
        );
    }
    let mut budget = MAX_SOURCE;
    let mut files: Vec<&crate::case::SourceFile> = case
        .files
        .iter()
        .filter(|f| f.role == Role::Design)
        .collect();
    // Files with the strongest evidence first.
    files.sort_by_key(|f| {
        ev.lines
            .iter()
            .position(|(p, ..)| p == &f.path)
            .unwrap_or(usize::MAX)
    });
    for f in files {
        let src = std::fs::read_to_string(&f.path).unwrap_or_default();
        let n = src.lines().count();
        let text = if src.len() <= budget {
            numbered(&src, 0, n)
        } else {
            // Windows around the evidence only.
            let mut t = String::new();
            for (_, l, ..) in ev.lines.iter().filter(|(p, ..)| p == &f.path).take(8) {
                let a = (*l as usize).saturating_sub(25);
                t.push_str(&numbered(&src, a, (a + 50).min(n)));
                t.push_str("  ...\n");
            }
            t
        };
        if text.is_empty() || text.len() > budget {
            continue;
        }
        budget -= text.len();
        let _ = writeln!(
            p,
            "\nDesign file {} (library {}):\n```vhdl\n{text}```",
            case.rel(&f.path).display(),
            f.library
        );
    }
    // The testbench lines the log points at.
    for f in case.files.iter().filter(|f| f.role == Role::Testbench) {
        let name = f.path.file_name().unwrap().to_string_lossy();
        if !ev.failure_log.contains(name.as_ref()) {
            continue;
        }
        let src = std::fs::read_to_string(&f.path).unwrap_or_default();
        let text = numbered(&src, 0, src.lines().count());
        if text.len() < budget {
            budget -= text.len();
            let _ = writeln!(
                p,
                "\nTestbench file {}:\n```vhdl\n{text}```",
                case.rel(&f.path).display()
            );
        }
    }
    Ok(p)
}

pub fn ask(prompt: &str, model: Option<&str>) -> Result<Answer> {
    let mut cmd = Command::new("claude");
    cmd.args(["-p", "--output-format", "json", "--tools", ""])
        .args(["--no-session-persistence", "--json-schema", SCHEMA]);
    if let Some(m) = model {
        cmd.args(["--model", m]);
    }
    cmd.current_dir(std::env::temp_dir());
    run(cmd, prompt, None)
}

/// How the agent is told to work; it runs in a directory holding `./case`.
pub fn agent_preamble(exe: &Path) -> String {
    format!(
        "The case is in ./case: case.toml lists the files in compile order with library and \
         role, and the tests; exactly one test has expect = \"fail\". `{exe} run case` \
         compiles and runs every test (add `--test NAME` for one; VHDL_DEBUG_LOG=1 prints \
         logs). Work only inside this directory: copy ./case to try edits and run the copy. \
         Do not look anything up online or fetch other versions of the project. Before you \
         answer, test your best patch: apply it to a copy and run every test; if the failing \
         test still fails or another test breaks, look further and try again. A patch that \
         only works around the symptom downstream is worse than one at the cause. Put missing \
         code where the project's own style would put it (a new case alternative just before \
         `when others`, a new assignment next to its siblings). You have a \
         limited number of turns: end with your answer in time.\n\n",
        exe = exe.display()
    )
}

/// Runs Claude as an agent in `dir` with file tools and a shell. `hide`
/// lists directories replaced by empty ones for the agent (answers).
pub fn ask_agent(
    prompt: &str,
    model: Option<&str>,
    dir: &Path,
    hide: &[PathBuf],
    timeout_s: u64,
) -> Result<Answer> {
    let mut claude: Vec<String> = [
        "timeout",
        &timeout_s.to_string(),
        "claude",
        "-p",
        "--output-format",
        "json",
        "--no-session-persistence",
        "--max-turns",
        "60",
        "--permission-mode",
        "acceptEdits",
        "--allowedTools",
        "Bash Read Edit Write Grep Glob",
        "--disallowedTools",
        "WebFetch WebSearch",
        "--json-schema",
        SCHEMA,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(m) = model {
        claude.extend(["--model".into(), m.into()]);
    }
    // Keep every tool call of the agent, to audit what it read.
    let log = std::env::var_os("VHDL_DEBUG_AGENT_LOG").map(PathBuf::from);
    if log.is_some() {
        claude[5] = "stream-json".into();
        claude.push("--verbose".into());
    }
    let mut cmd = if hide.is_empty() {
        let mut c = Command::new(&claude[0]);
        c.args(&claude[1..]);
        c
    } else {
        let mounts: String = hide
            .iter()
            .filter(|h| h.is_dir())
            .map(|h| format!("mount -t tmpfs none '{}' && ", h.display()))
            .collect();
        let mut c = Command::new("unshare");
        c.args(["-m", "sh", "-c", &format!("{mounts}exec \"$@\""), "sh"])
            .args(&claude);
        c
    };
    cmd.current_dir(dir);
    run(cmd, prompt, log.as_deref())
}

fn run(mut cmd: Command, prompt: &str, log: Option<&Path>) -> Result<Answer> {
    let out = cmd
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .context("cannot start `claude`")
        .and_then(|mut c| {
            use std::io::Write as _;
            c.stdin.take().unwrap().write_all(prompt.as_bytes())?;
            Ok(c.wait_with_output()?)
        })?;
    if !out.status.success() {
        bail!("claude failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    if let Some(l) = log {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(l)?;
        use std::io::Write as _;
        f.write_all(&out.stdout)?;
    }
    // Plain output is one object; stream output has a `result` line among others.
    let text = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = text
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v.get("type").and_then(|t| t.as_str()) == Some("result"))
        .map_or_else(|| serde_json::from_str(text.trim()), Ok)?;
    if std::env::var_os("VHDL_DEBUG_LOG").is_some() {
        let g = |k: &str| v.get(k).cloned().unwrap_or_default();
        eprintln!(
            "[claude] {} turns {} ms {} denials {}",
            g("subtype"),
            g("num_turns"),
            g("duration_ms"),
            g("permission_denials")
        );
    }
    let res = v
        .get("structured_output")
        .cloned()
        .or_else(|| {
            v.get("result")
                .and_then(|r| r.as_str())
                .and_then(|s| serde_json::from_str(extract_json(s)).ok())
        })
        .context("no structured answer from claude")?;
    Ok(serde_json::from_value(res)?)
}

fn extract_json(s: &str) -> &str {
    let a = s.find('{').unwrap_or(0);
    let b = s.rfind('}').map_or(s.len(), |i| i + 1);
    &s[a..b.max(a)]
}

/// Turns a patch into an edit of `src` if `old` occurs exactly once.
pub fn to_mutant(src: &str, p: &Patch) -> Option<Mutant> {
    let old = p.old.as_str();
    if old.is_empty() || src.matches(old).count() != 1 {
        return None;
    }
    let at = src.find(old)?;
    // Credit the lines the patch changes, not the context it quotes.
    let (a, b) = (old.as_bytes(), p.new.as_bytes());
    let mut pre = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    pre = a[..pre]
        .iter()
        .rposition(|c| *c == b'\n')
        .map_or(0, |i| i + 1);
    let max_suf = (a.len() - pre).min(b.len() - pre);
    let mut suf = (0..max_suf)
        .take_while(|i| a[a.len() - 1 - i] == b[b.len() - 1 - i])
        .count();
    // Keep only a suffix that starts a line.
    while suf > 0 && suf < a.len() && a[a.len() - suf - 1] != b'\n' {
        suf -= 1;
    }
    let start = at + pre;
    let mut line = 1 + src[..start].matches('\n').count() as u32;
    // A pure insertion is about the line above it.
    if a.len() - suf == pre && line > 1 {
        line -= 1;
    }
    Some(Mutant {
        line,
        edits: vec![Edit {
            start,
            end: at + old.len() - suf,
            text: p.new[pre..p.new.len() - suf].to_string(),
        }],
        what: format!("patch: {}", short(&p.new[pre..p.new.len() - suf])),
        family: "llm",
    })
}

fn short(s: &str) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.len() > 70 {
        format!(
            "{}...",
            &s[..s.char_indices().nth(67).map_or(s.len(), |(i, _)| i)]
        )
    } else {
        s
    }
}

/// Resolves a path as the model wrote it to a design file of the case.
pub fn resolve(case: &Case, p: &Path) -> Option<PathBuf> {
    case.files
        .iter()
        .find(|f| case.rel(&f.path) == p || f.path.ends_with(p))
        .map(|f| f.path.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_credits_changed_line() {
        let src = "a;\nb;\nc;\nd;\n";
        let p = Patch {
            file: "x.vhd".into(),
            old: "a;\nb;\nc;\n".into(),
            new: "a;\nB;\nc;\n".into(),
        };
        let m = to_mutant(src, &p).unwrap();
        assert_eq!(m.line, 2);
        assert_eq!(m.apply(src.as_bytes()), b"a;\nB;\nc;\nd;\n");
    }

    #[test]
    fn merge_votes() {
        let s = |l| Suspect {
            file: "a.vhd".into(),
            line: l,
        };
        let a = |v: Vec<u32>| Answer {
            suspects: v.into_iter().map(s).collect(),
            patches: vec![],
        };
        let m = merge(vec![a(vec![1, 2]), a(vec![2, 3]), a(vec![2, 1])]);
        let lines: Vec<u32> = m.suspects.iter().map(|s| s.line).collect();
        assert_eq!(lines, vec![2, 1, 3]);
    }

    #[test]
    fn insertion_credits_line_above() {
        let src = "a;\nb;\nc;\n";
        let p = Patch {
            file: "x.vhd".into(),
            old: "b;\nc;\n".into(),
            new: "b;\nx;\nc;\n".into(),
        };
        let m = to_mutant(src, &p).unwrap();
        assert_eq!(m.line, 2);
        assert_eq!(m.apply(src.as_bytes()), b"a;\nb;\nx;\nc;\n");
    }
}
