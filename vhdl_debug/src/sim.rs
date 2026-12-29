// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Drives NVC and GHDL as separate programs: analysis, elaboration, runs.

use crate::case::{Case, Simulator, SourceFile, Test};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// A directory with every library of a case analysed.
pub struct Workspace {
    pub dir: PathBuf,
    pub sim: Simulator,
    pub standard: String,
    libs: BTreeMap<String, PathBuf>,
    /// Root of the case whose files were analysed (`tb path` for VUnit).
    case_root: PathBuf,
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub cover: bool,
    /// Write a VCD of every signal to this path.
    pub wave: Option<PathBuf>,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct Outcome {
    pub passed: bool,
    pub timed_out: bool,
    pub log: String,
    pub elapsed: Duration,
    /// Cobertura XML when coverage was asked for.
    pub coverage: Option<PathBuf>,
}

impl Workspace {
    /// Analyses every file of `case` into libraries under `dir`.
    pub fn create(case: &Case, dir: &Path) -> Result<Workspace> {
        std::fs::create_dir_all(dir)?;
        let mut ws = Workspace {
            dir: dir.to_path_buf(),
            sim: case.simulator,
            standard: case.standard.clone(),
            libs: BTreeMap::new(),
            case_root: case.root.clone(),
        };
        for f in &case.files {
            let lib = dir.join("lib").join(f.library.to_lowercase());
            std::fs::create_dir_all(&lib)?;
            ws.libs.insert(f.library.clone(), lib);
        }
        for f in &case.files {
            ws.analyse(f, &f.path)?;
        }
        Ok(ws)
    }

    /// Makes an independent copy (for parallel workers).
    pub fn duplicate(&self, dir: &Path) -> Result<Workspace> {
        copy_dir(&self.dir.join("lib"), &dir.join("lib"))?;
        let libs = self
            .libs
            .iter()
            .map(|(k, v)| {
                let rel = v.strip_prefix(&self.dir).unwrap();
                (k.clone(), dir.join(rel))
            })
            .collect();
        Ok(Workspace {
            dir: dir.to_path_buf(),
            sim: self.sim,
            standard: self.standard.clone(),
            libs,
            case_root: self.case_root.clone(),
        })
    }

    fn nvc_std(&self) -> String {
        format!("--std={}", self.standard)
    }

    fn ghdl_std(&self) -> String {
        let s = &self.standard;
        format!("--std={}", &s[s.len() - 2..])
    }

    fn ghdl_paths(&self) -> Vec<String> {
        self.libs
            .values()
            .map(|p| format!("-P{}", p.display()))
            .collect()
    }

    /// Analyses `path` (possibly a changed copy of `file.path`) into the library of `file`.
    pub fn analyse(&self, file: &SourceFile, path: &Path) -> Result<()> {
        let lib = &self.libs[&file.library];
        let mut cmd = match self.sim {
            Simulator::Nvc => {
                let mut c = Command::new("nvc");
                c.arg(self.nvc_std())
                    .arg("-M")
                    .arg("256m")
                    .arg("-L")
                    .arg(self.dir.join("lib"))
                    .arg(format!("--work={}:{}", file.library, lib.display()))
                    .arg("-a")
                    .arg("--relaxed")
                    .arg(path);
                c
            }
            Simulator::Ghdl => {
                let mut c = Command::new("ghdl");
                c.arg("-a")
                    .arg(self.ghdl_std())
                    .args(["-frelaxed", "-fsynopsys"])
                    .arg(format!("--work={}", file.library))
                    .arg(format!("--workdir={}", lib.display()))
                    .args(self.ghdl_paths())
                    .arg(path);
                c
            }
        };
        let out = cmd
            .output()
            .with_context(|| format!("cannot start {:?}", self.sim))?;
        if !out.status.success() {
            bail!(
                "analysis of {} failed:\n{}{}",
                path.display(),
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        }
        Ok(())
    }

    /// Elaborates and runs one test.
    pub fn run(&self, test: &Test, opts: &RunOptions) -> Result<Outcome> {
        let out_dir = self.dir.join("out").join(sanitize(&test.name));
        if out_dir.exists() {
            std::fs::remove_dir_all(&out_dir)?;
        }
        std::fs::create_dir_all(&out_dir)?;
        let mut generics = test.generics.clone();
        if let Some(tc) = &test.vunit {
            generics.insert(
                "runner_cfg".into(),
                vunit_runner_cfg(tc, &out_dir, &self.case_root),
            );
        }
        let cover_db = out_dir.join("cover.ncdb");
        let lib = self
            .libs
            .get(&test.library)
            .with_context(|| format!("test {}: unknown library {}", test.name, test.library))?;
        let mut cmd = match self.sim {
            Simulator::Nvc => {
                let mut c = Command::new("nvc");
                c.arg(self.nvc_std())
                    .args(["-M", "256m", "-H", "1g"])
                    .arg("-L")
                    .arg(self.dir.join("lib"))
                    .arg(format!("--work={}:{}", test.library, lib.display()))
                    .args(["-e", "--jit", "--no-save"]);
                if opts.cover {
                    c.arg("--cover=statement,branch")
                        .arg(format!("--cover-file={}", cover_db.display()));
                }
                for (k, v) in &generics {
                    c.arg(format!("-g{k}={v}"));
                }
                c.arg(&test.top).arg("-r").arg("--exit-severity=error");
                if let Some(w) = &opts.wave {
                    c.arg(format!("--wave={}", w.display()))
                        .args(["--format=vcd", "--dump-arrays"]);
                }
                c
            }
            Simulator::Ghdl => {
                let mut c = Command::new("ghdl");
                c.arg("--elab-run")
                    .arg(self.ghdl_std())
                    .args(["-frelaxed", "-fsynopsys"])
                    .arg(format!("--work={}", test.library))
                    .arg(format!("--workdir={}", lib.display()))
                    .args(self.ghdl_paths())
                    .arg(&test.top);
                for (k, v) in &generics {
                    c.arg(format!("-g{k}={v}"));
                }
                c.arg("--assert-level=error");
                if let Some(w) = &opts.wave {
                    c.arg(format!("--vcd={}", w.display()));
                }
                c
            }
        };
        cmd.current_dir(&out_dir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let timeout = opts
            .timeout
            .or(test.timeout_s.map(Duration::from_secs))
            .unwrap_or(Duration::from_secs(300));
        let start = Instant::now();
        let (status, log, timed_out) = run_with_timeout(cmd, timeout)?;
        let elapsed = start.elapsed();
        let mut passed = status && !timed_out;
        if test.vunit.is_some() {
            let res = out_dir.join("vunit_results");
            passed = !timed_out
                && std::fs::read_to_string(res)
                    .map(|s| s.contains("test_suite_done"))
                    .unwrap_or(false);
        }
        let coverage = if opts.cover && cover_db.exists() {
            let xml = out_dir.join("cover.xml");
            let st = Command::new("nvc")
                .current_dir(&out_dir)
                .arg("--cover-export")
                .arg("--format=cobertura")
                .arg("-o")
                .arg(&xml)
                .arg(&cover_db)
                .output()?;
            st.status.success().then_some(xml)
        } else {
            None
        };
        Ok(Outcome {
            passed,
            timed_out,
            log,
            elapsed,
            coverage,
        })
    }
}

fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<(bool, String, bool)> {
    let mut child = cmd.spawn().context("cannot start simulator")?;
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || read_all(stdout));
    let t_err = std::thread::spawn(move || read_all(stderr));
    let start = Instant::now();
    let (ok, timed_out) = loop {
        if let Some(st) = child.try_wait()? {
            break (st.success(), false);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            break (false, true);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let mut log = t_out.join().unwrap_or_default();
    log.push_str(&t_err.join().unwrap_or_default());
    Ok((ok, log, timed_out))
}

fn read_all(mut r: impl std::io::Read) -> String {
    let mut buf = Vec::new();
    let _ = r.read_to_end(&mut buf);
    // Keep the tail only: some benches print a lot.
    const MAX: usize = 1 << 20;
    if buf.len() > MAX {
        buf.drain(..buf.len() - MAX);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub fn vunit_runner_cfg(test_case: &str, out: &Path, tb_path: &Path) -> String {
    fn esc(s: &str) -> String {
        s.replace(':', "::").replace(',', ",,")
    }
    let mut cfg = BTreeMap::new();
    cfg.insert("active python runner", "true".to_string());
    cfg.insert("enabled_test_cases", test_case.replace(',', ",,"));
    cfg.insert("output path", format!("{}/", out.display()));
    cfg.insert("tb path", format!("{}/", tb_path.display()));
    // Fixed, so randomised benches repeat.
    cfg.insert("seed", "0123456789abcdef".to_string());
    cfg.insert("use_color", "false".to_string());
    cfg.iter()
        .map(|(k, v)| format!("{} : {}", esc(k), esc(v)))
        .collect::<Vec<_>>()
        .join(",")
}

fn sanitize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let dst = to.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_dir(&e.path(), &dst)?;
        } else {
            std::fs::copy(e.path(), dst)?;
        }
    }
    Ok(())
}
