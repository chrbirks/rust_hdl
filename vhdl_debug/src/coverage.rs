// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, chrbirks

//! Line coverage from NVC's Cobertura export.

use anyhow::Result;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub type Line = (PathBuf, u32);

/// Hit count per (file, line). Lines NVC tracks but never ran have 0 hits.
#[derive(Debug, Default, Clone)]
pub struct LineHits {
    pub hits: BTreeMap<Line, u64>,
}

impl LineHits {
    pub fn parse(xml: &Path, base: &Path) -> Result<LineHits> {
        let text = std::fs::read_to_string(xml)?;
        let class = Regex::new(r#"<class [^>]*filename="([^"]*)""#).unwrap();
        let line = Regex::new(r#"<line number="(\d+)" hits="(\d+)""#).unwrap();
        let mut hits = BTreeMap::new();
        let mut file: Option<PathBuf> = None;
        for l in text.lines() {
            if let Some(c) = class.captures(l) {
                let p = PathBuf::from(&c[1]);
                file = Some(if p.is_absolute() { p } else { base.join(p) });
            } else if let (Some(c), Some(f)) = (line.captures(l), &file) {
                let n: u32 = c[1].parse()?;
                let h: u64 = c[2].parse()?;
                // A file can appear in several classes (one per design unit).
                *hits.entry((f.clone(), n)).or_insert(0) += h;
            }
        }
        Ok(LineHits { hits })
    }

    pub fn covered(&self) -> impl Iterator<Item = &Line> {
        self.hits.iter().filter(|(_, h)| **h > 0).map(|(l, _)| l)
    }
}

/// Ochiai suspiciousness of each line given failing and passing runs.
pub fn ochiai(failing: &[LineHits], passing: &[LineHits]) -> BTreeMap<Line, f64> {
    let total_fail = failing.len() as f64;
    let mut ef: BTreeMap<&Line, f64> = BTreeMap::new();
    let mut ep: BTreeMap<&Line, f64> = BTreeMap::new();
    let mut all: BTreeSet<&Line> = BTreeSet::new();
    for f in failing {
        for l in f.covered() {
            *ef.entry(l).or_default() += 1.0;
            all.insert(l);
        }
    }
    for p in passing {
        for l in p.covered() {
            *ep.entry(l).or_default() += 1.0;
            all.insert(l);
        }
    }
    all.into_iter()
        .map(|l| {
            let f = ef.get(l).copied().unwrap_or(0.0);
            let p = ep.get(l).copied().unwrap_or(0.0);
            let s = if f == 0.0 {
                0.0
            } else {
                f / (total_fail * (f + p)).sqrt()
            };
            (l.clone(), s)
        })
        .collect()
}
