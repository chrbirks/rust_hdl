// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Case manifests (`case.toml`), see `cases/FORMAT.md`.

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Simulator {
    #[default]
    Nvc,
    Ghdl,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    Design,
    Testbench,
    Framework,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Expect {
    #[default]
    Pass,
    Fail,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SourceFile {
    pub library: String,
    pub path: PathBuf,
    #[serde(default)]
    pub role: Role,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Test {
    pub name: String,
    pub library: String,
    pub top: String,
    #[serde(default)]
    pub generics: BTreeMap<String, String>,
    /// VUnit test case name; `Some("")` for an anonymous VUnit bench.
    #[serde(default)]
    pub vunit: Option<String>,
    #[serde(default)]
    pub expect: Expect,
    #[serde(default)]
    pub timeout_s: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Symptom {
    pub signal: String,
    pub cycle: usize,
    pub expected: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Replay {
    pub top: String,
    pub library: String,
    #[serde(default)]
    pub generics: BTreeMap<String, String>,
    pub clock: String,
    pub recording: PathBuf,
    #[serde(default)]
    pub reset: Option<String>,
    #[serde(default)]
    pub symptom: Option<Symptom>,
    /// Inputs held at a constant on the board and so not recorded.
    #[serde(default)]
    pub constants: BTreeMap<String, String>,
    /// Read of a RAM word another port writes at the same edge: "x"
    /// (unknown, default), "old" or "new" data.
    #[serde(default)]
    pub ram_collisions: Option<String>,
    /// Register and RAM contents at power-up where the design gives none:
    /// "x" (unknown, default) or "zero" (as on most FPGAs).
    #[serde(default)]
    pub power_up: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Case {
    pub id: String,
    #[serde(default)]
    pub simulator: Simulator,
    #[serde(default = "default_standard")]
    pub standard: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "file")]
    pub files: Vec<SourceFile>,
    #[serde(default, rename = "test")]
    pub tests: Vec<Test>,
    #[serde(default)]
    pub replay: Option<Replay>,
    /// Directory holding `case.toml`; file paths are relative to it.
    #[serde(skip)]
    pub root: PathBuf,
}

fn default_standard() -> String {
    "2008".to_string()
}

/// Extra files and tests appended to a case (hidden tests).
#[derive(Debug, Clone, Deserialize, Default)]
pub struct Extra {
    #[serde(default, rename = "file")]
    pub files: Vec<SourceFile>,
    #[serde(default, rename = "test")]
    pub tests: Vec<Test>,
}

impl Case {
    pub fn load(dir: &Path) -> Result<Case> {
        let dir = dir
            .canonicalize()
            .with_context(|| format!("no case at {}", dir.display()))?;
        let manifest = dir.join("case.toml");
        let text = std::fs::read_to_string(&manifest)
            .with_context(|| format!("cannot read {}", manifest.display()))?;
        let mut case: Case =
            toml::from_str(&text).with_context(|| format!("in {}", manifest.display()))?;
        case.root = dir;
        for f in &mut case.files {
            f.path = case.root.join(&f.path);
        }
        if case.replay.is_none() && case.failing_test().is_none() {
            bail!("{}: no test with expect = \"fail\"", case.id);
        }
        Ok(case)
    }

    /// Appends files and tests from an extra manifest (paths relative to it).
    pub fn add_extra(&mut self, manifest: &Path) -> Result<()> {
        let text = std::fs::read_to_string(manifest)
            .with_context(|| format!("cannot read {}", manifest.display()))?;
        let extra: Extra = toml::from_str(&text)?;
        let base = manifest.parent().unwrap_or(Path::new("."));
        for mut f in extra.files {
            f.path = base.join(&f.path);
            self.files.push(f);
        }
        self.tests.extend(extra.tests);
        Ok(())
    }

    pub fn failing_test(&self) -> Option<&Test> {
        self.tests.iter().find(|t| t.expect == Expect::Fail)
    }

    pub fn passing_tests(&self) -> impl Iterator<Item = &Test> {
        self.tests.iter().filter(|t| t.expect == Expect::Pass)
    }

    /// Path as written in the manifest, for reports.
    pub fn rel<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.root).unwrap_or(path)
    }
}
