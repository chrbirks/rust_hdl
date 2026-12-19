// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this file,
// You can obtain one at http://mozilla.org/MPL/2.0/.
//
// Copyright (c) 2026, Olof Kraigher olof.kraigher@gmail.com

//! Reports which files a configuration analyzes, excludes or does not mention, and why

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::{Serialize, Serializer};

use crate::config::{Config, LibraryConfig};
use crate::data::{FilePath, NullMessages};
use crate::project::Project;

/// The file extensions that folder scans look for by default
pub const DEFAULT_EXTENSIONS: [&str; 2] = ["vhd", "vhdl"];

/// A library pattern that matches a file
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PatternHit {
    pub library: String,
    pub pattern: String,
    /// The configuration file that defines the library
    #[serde(serialize_with = "lossy_opt_path")]
    pub config_file: Option<PathBuf>,
    pub is_third_party: bool,
}

impl PatternHit {
    fn new(library: &LibraryConfig, pattern: &str) -> PatternHit {
        PatternHit {
            library: library.name().to_owned(),
            pattern: pattern.to_owned(),
            config_file: library.config_file().map(Path::to_owned),
            is_third_party: library.is_third_party(),
        }
    }
}

impl fmt::Display for PatternHit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "library '{}' pattern '{}'", self.library, self.pattern)?;
        if let Some(config_file) = &self.config_file {
            write!(f, " ({})", config_file.display())?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FileStatus {
    /// At least one library includes the file without excluding it
    Analyzed {
        libraries: Vec<PatternHit>,
        /// Exclude patterns of other libraries that also include the file
        excluded_by: Vec<PatternHit>,
    },
    /// The file is included like an analyzed file, but is not loaded. It could not be read
    /// or, in a running language server, was added after the project was loaded.
    LoadFailed { libraries: Vec<PatternHit> },
    /// The file matches an exclude pattern in every library that includes it.
    /// `included_by` is empty if only exclude patterns match the file.
    Excluded {
        included_by: Vec<PatternHit>,
        excluded_by: Vec<PatternHit>,
    },
    /// No pattern of any library matches the file
    Unlisted,
    /// The path does not exist
    Missing,
}

impl FileStatus {
    pub fn is_analyzed(&self) -> bool {
        matches!(self, FileStatus::Analyzed { .. })
    }

    pub fn is_excluded(&self) -> bool {
        matches!(self, FileStatus::Excluded { .. })
    }

    pub fn is_unlisted(&self) -> bool {
        matches!(self, FileStatus::Unlisted)
    }
}

/// Additional findings that help to explain the status of a file
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "hint", rename_all = "snake_case")]
pub enum Hint {
    /// The file is not below the folder of the project configuration file
    OutsideRoot {
        #[serde(serialize_with = "lossy_path")]
        root: PathBuf,
    },
    /// The configuration reaches the file under another path, for example through a symbolic
    /// link or a pattern containing `..`. The language server looks up files by their exact
    /// path and treats the file as not part of the project when opened under the queried path.
    KnownAs {
        #[serde(serialize_with = "lossy_path")]
        path: PathBuf,
    },
    /// A library definition that was replaced by a later configuration file includes the file
    ShadowedLibrary { hit: PatternHit },
    /// An exclude pattern matches a folder above the file. Exclude patterns only apply to the
    /// paths they match, not to the files below a matched folder.
    ExcludedDirectory {
        #[serde(serialize_with = "lossy_path")]
        directory: PathBuf,
        hit: PatternHit,
    },
    /// A wildcard pattern includes other files of the same folder, but not this one
    SameFolder { hit: PatternHit },
    /// A wildcard pattern includes files of a folder above the file, but does not reach into
    /// the folder of the file. `*` does not cross folder boundaries, `**` does.
    ParentFolder {
        #[serde(serialize_with = "lossy_path")]
        directory: PathBuf,
        hit: PatternHit,
    },
    /// A wildcard pattern covers a folder above the file, but does not match the file.
    /// Each `*` matches exactly one folder level, `**` matches any depth.
    PatternFolder {
        #[serde(serialize_with = "lossy_path")]
        directory: PathBuf,
        hit: PatternHit,
    },
    /// An exclude pattern of a library that includes the file matches no file at all
    UnmatchedExclude { hit: PatternHit },
    /// The file extension is not one of those that folder scans look for
    Extension { extensions: Vec<String> },
}

impl fmt::Display for Hint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Hint::OutsideRoot { root } => {
                write!(f, "outside project root {}", root.display())
            }
            Hint::KnownAs { path } => write!(
                f,
                "the configuration reaches this file as {}; vhdl_ls matches files by exact path \
                 and does not treat the queried path as part of the project",
                path.display()
            ),
            Hint::ShadowedLibrary { hit } => write!(
                f,
                "included by {hit}, but that library definition was replaced by a later \
                 configuration file"
            ),
            Hint::ExcludedDirectory { directory, hit } => write!(
                f,
                "exclude of {hit} matches the folder {} itself, which does not exclude the \
                 files below it",
                directory.display()
            ),
            Hint::SameFolder { hit } => write!(
                f,
                "{hit} includes other files of the same folder, but does not match this file"
            ),
            Hint::ParentFolder { directory, hit } => write!(
                f,
                "{hit} includes files in {}, but does not match this file in a subfolder; \
                 '*' does not cross folder boundaries, '**' does",
                directory.display()
            ),
            Hint::PatternFolder { directory, hit } => write!(
                f,
                "{hit} covers the folder {}, but does not match this file; \
                 each '*' matches exactly one folder level, '**' matches any depth",
                directory.display()
            ),
            Hint::UnmatchedExclude { hit } => write!(
                f,
                "exclude of {hit} matches no file at all; \
                 each '*' matches exactly one folder level, '**' matches any depth"
            ),
            Hint::Extension { extensions } => {
                write!(f, "file extension is not one of: {}", extensions.join(", "))
            }
        }
    }
}

/// The status of one file together with the reasons for it
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileReport {
    #[serde(serialize_with = "lossy_path")]
    pub path: PathBuf,
    #[serde(flatten)]
    pub status: FileStatus,
    pub hints: Vec<Hint>,
}

impl fmt::Display for FileReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.path.display();
        match &self.status {
            FileStatus::Analyzed {
                libraries,
                excluded_by,
            } => {
                writeln!(f, "{path}: analyzed")?;
                for hit in libraries {
                    writeln!(f, "  included by {hit}")?;
                }
                for hit in excluded_by {
                    writeln!(
                        f,
                        "  excluded by {hit}, which does not affect other libraries"
                    )?;
                }
            }
            FileStatus::LoadFailed { libraries } => {
                writeln!(f, "{path}: included, but not loaded")?;
                for hit in libraries {
                    writeln!(f, "  included by {hit}")?;
                }
                writeln!(
                    f,
                    "  the file could not be read, or was added after the project was loaded"
                )?;
            }
            FileStatus::Excluded {
                included_by,
                excluded_by,
            } => {
                writeln!(f, "{path}: excluded")?;
                for hit in included_by {
                    writeln!(f, "  included by {hit}")?;
                }
                if included_by.is_empty() {
                    writeln!(f, "  no files pattern matches this file")?;
                }
                for hit in excluded_by {
                    writeln!(f, "  excluded by {hit}")?;
                }
            }
            FileStatus::Unlisted => {
                writeln!(f, "{path}: not listed")?;
                writeln!(f, "  no library pattern matches this file")?;
            }
            FileStatus::Missing => {
                writeln!(f, "{path}: does not exist")?;
            }
        }
        for hint in self.hints.iter() {
            writeln!(f, "  {hint}")?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct FileEntry {
    included_by: Vec<PatternHit>,
    excluded_by: Vec<PatternHit>,
    load_failed: bool,
}

impl FileEntry {
    fn status(&self) -> FileStatus {
        let is_excluded_in = |library: &str| self.excluded_by.iter().any(|e| e.library == library);
        let (excluded, libraries): (Vec<_>, Vec<_>) = self
            .included_by
            .iter()
            .cloned()
            .partition(|hit| is_excluded_in(&hit.library));
        if libraries.is_empty() {
            FileStatus::Excluded {
                included_by: excluded,
                excluded_by: self.excluded_by.clone(),
            }
        } else if self.load_failed {
            FileStatus::LoadFailed { libraries }
        } else {
            FileStatus::Analyzed {
                libraries,
                excluded_by: self.excluded_by.clone(),
            }
        }
    }
}

/// The files that the patterns of a configuration match, with the patterns responsible
pub struct FileInventory {
    root: Option<PathBuf>,
    entries: BTreeMap<PathBuf, FileEntry>,
    // Folders matched by exclude patterns
    excluded_dirs: BTreeMap<PathBuf, Vec<PatternHit>>,
    // Wildcard patterns by the folders in which they include files
    included_dirs: BTreeMap<PathBuf, Vec<PatternHit>>,
    // Wildcard patterns with the folder that their literal leading part names
    pattern_dirs: Vec<(PathBuf, PatternHit)>,
    // Exclude patterns that match nothing, by library
    unmatched_excludes: BTreeMap<String, Vec<PatternHit>>,
    // Files included by replaced library definitions
    shadowed: BTreeMap<PathBuf, Vec<PatternHit>>,
    // Maps the canonical path of each entry to the path it is known as
    canonical: BTreeMap<PathBuf, PathBuf>,
}

impl FileInventory {
    /// `root` is the folder of the project configuration file, if there is one
    pub fn from_config(config: &Config, root: Option<&Path>) -> FileInventory {
        let mut entries: BTreeMap<PathBuf, FileEntry> = BTreeMap::new();
        let mut excluded_dirs: BTreeMap<PathBuf, Vec<PatternHit>> = BTreeMap::new();
        let mut included_dirs: BTreeMap<PathBuf, Vec<PatternHit>> = BTreeMap::new();
        let mut pattern_dirs = Vec::new();
        let mut unmatched_excludes: BTreeMap<String, Vec<PatternHit>> = BTreeMap::new();

        for library in config.iter_libraries() {
            // The project reports problems with the patterns when it loads the same files
            let resolved = library.resolve_files(&mut NullMessages);
            for (pattern, files) in resolved.included.iter() {
                let hit = PatternHit::new(library, pattern);
                if let Some(directory) = literal_folder(pattern) {
                    pattern_dirs.push((directory, hit.clone()));
                }
                for file in files {
                    let path = project_path(file);
                    if is_wildcard(pattern) {
                        if let Some(parent) = path.parent() {
                            let hits = included_dirs.entry(parent.to_owned()).or_default();
                            if !hits.contains(&hit) {
                                hits.push(hit.clone());
                            }
                        }
                    }
                    entries
                        .entry(path)
                        .or_default()
                        .included_by
                        .push(hit.clone());
                }
            }
            for (pattern, files) in resolved.excluded.iter() {
                if files.is_empty() {
                    unmatched_excludes
                        .entry(library.name().to_owned())
                        .or_default()
                        .push(PatternHit::new(library, pattern));
                }
                for file in files {
                    let hit = PatternHit::new(library, pattern);
                    if file.is_dir() {
                        excluded_dirs
                            .entry(project_path(file))
                            .or_default()
                            .push(hit);
                    } else {
                        entries
                            .entry(project_path(file))
                            .or_default()
                            .excluded_by
                            .push(hit);
                    }
                }
            }
        }

        let mut shadowed: BTreeMap<PathBuf, Vec<PatternHit>> = BTreeMap::new();
        for library in config.shadowed_libraries() {
            let resolved = library.resolve_files(&mut NullMessages);
            let file_names = resolved.file_names();
            for (pattern, files) in resolved.included.iter() {
                for file in files.intersection(&file_names) {
                    shadowed
                        .entry(project_path(file))
                        .or_default()
                        .push(PatternHit::new(library, pattern));
                }
            }
        }

        for entry in entries.values_mut() {
            entry.included_by.sort_by(|a, b| a.library.cmp(&b.library));
            entry.excluded_by.sort_by(|a, b| a.library.cmp(&b.library));
        }

        let canonical = entries
            .keys()
            .chain(shadowed.keys())
            .filter_map(|path| Some((dunce::canonicalize(path).ok()?, path.clone())))
            .collect();

        FileInventory {
            root: root.map(|root| dunce::canonicalize(root).unwrap_or_else(|_| clean(root))),
            entries,
            excluded_dirs,
            included_dirs,
            pattern_dirs,
            unmatched_excludes,
            shadowed,
            canonical,
        }
    }

    /// Mark the files that the project was expected to load but did not
    pub fn mark_load_failures(&mut self, project: &Project) {
        let loaded: BTreeSet<PathBuf> = project
            .files()
            .map(|file| project_path(file.file_name()))
            .collect();
        for (path, entry) in self.entries.iter_mut() {
            entry.load_failed = !loaded.contains(path);
        }
    }

    pub fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    fn report(&self, path: &Path, entry: &FileEntry) -> FileReport {
        FileReport {
            path: path.to_owned(),
            status: entry.status(),
            hints: Vec::new(),
        }
    }

    /// All files that are analyzed or failed to load, sorted by path
    pub fn analyzed(&self) -> impl Iterator<Item = FileReport> + '_ {
        self.entries
            .iter()
            .map(|(path, entry)| self.report(path, entry))
            .filter(|report| !report.status.is_excluded())
    }

    /// All files that are excluded, sorted by path
    pub fn excluded(&self) -> impl Iterator<Item = FileReport> + '_ {
        self.entries
            .iter()
            .map(|(path, entry)| self.report(path, entry))
            .filter(|report| report.status.is_excluded())
    }

    /// Explain the status of a single file.
    /// `extensions` are the file extensions that a folder scan would consider.
    pub fn status_of(&self, path: &Path, extensions: &[String]) -> FileReport {
        // The path as an editor would report it
        let path = clean(&project_path(path));
        let canonical = dunce::canonicalize(&path).ok();
        let mut hints = Vec::new();

        // The path under which the configuration knows the file
        let known_as = if self.entries.contains_key(&path) || self.shadowed.contains_key(&path) {
            Some(&path)
        } else {
            canonical
                .as_ref()
                .and_then(|canonical| self.canonical.get(canonical))
        };

        let entry = known_as.and_then(|known_as| self.entries.get(known_as));
        let status = match entry {
            Some(entry) => entry.status(),
            None if path.exists() => FileStatus::Unlisted,
            None => FileStatus::Missing,
        };

        if status == FileStatus::Missing {
            return FileReport {
                path,
                status,
                hints,
            };
        }

        if let Some(known_as) = known_as {
            if *known_as != path && entry.is_some() {
                hints.push(Hint::KnownAs {
                    path: known_as.clone(),
                });
            }
        }

        if !status.is_analyzed() {
            let shadowed = known_as.and_then(|known_as| self.shadowed.get(known_as));
            for hit in shadowed.into_iter().flatten() {
                hints.push(Hint::ShadowedLibrary { hit: hit.clone() });
            }
        }

        if !status.is_excluded() {
            for directory in path.ancestors().skip(1) {
                for hit in self.excluded_dirs.get(directory).into_iter().flatten() {
                    hints.push(Hint::ExcludedDirectory {
                        directory: directory.to_owned(),
                        hit: hit.clone(),
                    });
                }
            }
        }

        if let FileStatus::Analyzed { libraries, .. } | FileStatus::LoadFailed { libraries } =
            &status
        {
            let mut seen = BTreeSet::new();
            for library in libraries.iter().map(|hit| &hit.library) {
                if seen.insert(library) {
                    for hit in self.unmatched_excludes.get(library).into_iter().flatten() {
                        hints.push(Hint::UnmatchedExclude { hit: hit.clone() });
                    }
                }
            }
        }

        if status.is_unlisted() {
            // The nearest folder in which a wildcard pattern includes files
            let nearest = path
                .ancestors()
                .skip(1)
                .find_map(|dir| Some((dir, self.included_dirs.get(dir)?)));
            if let Some((directory, hits)) = nearest {
                for hit in hits.iter().cloned() {
                    hints.push(if Some(directory) == path.parent() {
                        Hint::SameFolder { hit }
                    } else {
                        Hint::ParentFolder {
                            directory: directory.to_owned(),
                            hit,
                        }
                    });
                }
            }
            // Other wildcard patterns that cover a folder above the file
            for (directory, hit) in self.pattern_dirs.iter() {
                let mentioned = hints.iter().any(|hint| match hint {
                    Hint::SameFolder { hit: other } | Hint::ParentFolder { hit: other, .. } => {
                        other == hit
                    }
                    _ => false,
                });
                if !mentioned && path.starts_with(directory) {
                    hints.push(Hint::PatternFolder {
                        directory: directory.clone(),
                        hit: hit.clone(),
                    });
                }
            }
            if !has_extension(&path, extensions) {
                hints.push(Hint::Extension {
                    extensions: extensions.to_vec(),
                });
            }
            if let Some(root) = &self.root {
                if !canonical.as_ref().unwrap_or(&path).starts_with(root) {
                    hints.push(Hint::OutsideRoot { root: root.clone() });
                }
            }
        }

        FileReport {
            path,
            status,
            hints,
        }
    }

    /// Report every file with one of `extensions` below `dir`, sorted by path.
    /// Symbolic links to folders are not followed.
    pub fn scan_dir(&self, dir: &Path, extensions: &[String]) -> Vec<FileReport> {
        let mut files = Vec::new();
        collect_files(dir, extensions, &mut files);
        files.sort();
        files
            .iter()
            .map(|file| self.status_of(file, extensions))
            .collect()
    }
}

fn collect_files(dir: &Path, extensions: &[String], files: &mut Vec<PathBuf>) {
    let Ok(read_dir) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read_dir.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            collect_files(&path, extensions, files);
        } else if has_extension(&path, extensions) && path.is_file() {
            files.push(path);
        }
    }
}

fn has_extension(path: &Path, extensions: &[String]) -> bool {
    path.extension().is_some_and(|extension| {
        let extension = extension.to_string_lossy();
        extensions
            .iter()
            .any(|ext| ext.trim_start_matches('.').eq_ignore_ascii_case(&extension))
    })
}

fn is_wildcard(pattern: &str) -> bool {
    pattern.chars().any(|chr| matches!(chr, '?' | '*' | '['))
}

/// The folder named by the components of a wildcard pattern that precede its first wildcard
fn literal_folder(pattern: &str) -> Option<PathBuf> {
    if !is_wildcard(pattern) {
        return None;
    }
    let literal: PathBuf = Path::new(pattern)
        .components()
        .take_while(|component| !is_wildcard(&component.as_os_str().to_string_lossy()))
        .collect();
    Some(clean(&project_path(&literal)))
}

/// The path that the project uses to identify a file
fn project_path(path: &Path) -> PathBuf {
    FilePath::new(path).to_path_buf()
}

/// Remove `.` and resolve `..` components without consulting the file system
fn clean(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(result.components().next_back(), Some(Component::Normal(_))) {
                    result.pop();
                } else if !result.has_root() {
                    result.push(component);
                }
            }
            _ => result.push(component),
        }
    }
    result
}

fn lossy_path<S: Serializer>(path: &Path, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

fn lossy_opt_path<S: Serializer>(path: &Option<PathBuf>, serializer: S) -> Result<S::Ok, S::Error> {
    match path {
        Some(path) => serializer.serialize_some(&*path.to_string_lossy()),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use std::fs;
    use tempfile::TempDir;

    /// A temporary folder with a `proj` folder as project root
    struct Fixture {
        _tempdir: TempDir,
        base: PathBuf,
        root: PathBuf,
    }

    impl Fixture {
        /// Create empty files; paths are relative to the project root
        fn new(files: &[&str]) -> Fixture {
            let tempdir = tempfile::tempdir().unwrap();
            let base = dunce::canonicalize(tempdir.path()).unwrap();
            let root = base.join("proj");
            fs::create_dir(&root).unwrap();
            let fixture = Fixture {
                _tempdir: tempdir,
                base,
                root,
            };
            for file in files {
                fixture.touch(file);
            }
            fixture
        }

        fn touch(&self, file: &str) -> PathBuf {
            let path = clean(&self.root.join(file));
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "").unwrap();
            path
        }

        fn path(&self, file: &str) -> PathBuf {
            self.root.join(file)
        }

        fn config(&self, toml: &str) -> Config {
            Config::from_str(toml, &self.root).unwrap()
        }

        fn inventory(&self, toml: &str) -> FileInventory {
            FileInventory::from_config(&self.config(toml), Some(&self.root))
        }

        fn hit(&self, library: &str, pattern: &str) -> PatternHit {
            PatternHit {
                library: library.to_owned(),
                pattern: self.path(pattern).to_str().unwrap().to_owned(),
                config_file: None,
                is_third_party: false,
            }
        }

        fn analyzed(&self, hits: &[(&str, &str)]) -> FileStatus {
            FileStatus::Analyzed {
                libraries: hits.iter().map(|(l, p)| self.hit(l, p)).collect(),
                excluded_by: vec![],
            }
        }

        fn excluded(&self, included: &[(&str, &str)], excluded: &[(&str, &str)]) -> FileStatus {
            FileStatus::Excluded {
                included_by: included.iter().map(|(l, p)| self.hit(l, p)).collect(),
                excluded_by: excluded.iter().map(|(l, p)| self.hit(l, p)).collect(),
            }
        }
    }

    fn exts() -> Vec<String> {
        DEFAULT_EXTENSIONS.map(str::to_owned).to_vec()
    }

    fn status(inventory: &FileInventory, path: &Path) -> FileReport {
        inventory.status_of(path, &exts())
    }

    fn paths(reports: impl IntoIterator<Item = FileReport>) -> Vec<PathBuf> {
        reports.into_iter().map(|report| report.path).collect()
    }

    #[test]
    fn analyzed_file_reports_library_and_pattern() {
        let fx = Fixture::new(&["a.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['*.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("a.vhd")),
            FileReport {
                path: fx.path("a.vhd"),
                status: fx.analyzed(&[("lib", "*.vhd")]),
                hints: vec![],
            }
        );
    }

    #[test]
    fn relative_query_is_resolved() {
        let fx = Fixture::new(&["src/a.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd']");
        let report = status(&inventory, &fx.path("src/../src/./a.vhd"));
        assert_eq!(report.path, fx.path("src/a.vhd"));
        assert_eq!(report.status, fx.analyzed(&[("lib", "src/*.vhd")]));
        assert_eq!(report.hints, vec![]);
    }

    #[test]
    fn file_excluded_by_literal_and_by_wildcard() {
        let fx = Fixture::new(&["a.vhd", "b1.vhd", "b2.vhd", "c.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['*.vhd']
lib.exclude = ['a.vhd', 'b*.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("a.vhd")).status,
            fx.excluded(&[("lib", "*.vhd")], &[("lib", "a.vhd")])
        );
        assert_eq!(
            status(&inventory, &fx.path("b2.vhd")).status,
            fx.excluded(&[("lib", "*.vhd")], &[("lib", "b*.vhd")])
        );
        assert_eq!(
            status(&inventory, &fx.path("c.vhd")).status,
            fx.analyzed(&[("lib", "*.vhd")])
        );
        assert_eq!(paths(inventory.analyzed()), vec![fx.path("c.vhd")]);
        assert_eq!(
            paths(inventory.excluded()),
            vec![fx.path("a.vhd"), fx.path("b1.vhd"), fx.path("b2.vhd")]
        );
    }

    #[test]
    fn file_matched_by_several_exclude_patterns_reports_all() {
        let fx = Fixture::new(&["src/old/a_tb.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd']
lib.exclude = ['src/old/*.vhd', 'src/**/*_tb.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/old/a_tb.vhd")).status,
            fx.excluded(
                &[("lib", "src/**/*.vhd")],
                &[("lib", "src/old/*.vhd"), ("lib", "src/**/*_tb.vhd")]
            )
        );
    }

    #[test]
    fn recursive_include_reaches_subfolders() {
        let fx = Fixture::new(&["src/a.vhd", "src/sub/b.vhd", "src/sub/deep/er/c.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/**/*.vhd']");
        for file in ["src/a.vhd", "src/sub/b.vhd", "src/sub/deep/er/c.vhd"] {
            let report = status(&inventory, &fx.path(file));
            assert_eq!(
                report.status,
                fx.analyzed(&[("lib", "src/**/*.vhd")]),
                "{file}"
            );
            assert_eq!(report.hints, vec![], "{file}");
        }
    }

    #[test]
    fn recursive_exclude_of_subfolder_in_recursive_include() {
        let fx = Fixture::new(&[
            "src/a.vhd",
            "src/sub/b.vhd",
            "src/old/c.vhd",
            "src/old/deep/d.vhd",
            "src/older/e.vhd",
        ]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd']
lib.exclude = ['src/old/**/*.vhd']
",
        );
        let excluded = fx.excluded(&[("lib", "src/**/*.vhd")], &[("lib", "src/old/**/*.vhd")]);
        assert_eq!(
            status(&inventory, &fx.path("src/old/c.vhd")).status,
            excluded
        );
        assert_eq!(
            status(&inventory, &fx.path("src/old/deep/d.vhd")).status,
            excluded
        );
        // A sibling folder with a similar name is not affected
        for file in ["src/a.vhd", "src/sub/b.vhd", "src/older/e.vhd"] {
            let report = status(&inventory, &fx.path(file));
            assert_eq!(
                report.status,
                fx.analyzed(&[("lib", "src/**/*.vhd")]),
                "{file}"
            );
            assert_eq!(report.hints, vec![], "{file}");
        }
        assert_eq!(
            paths(inventory.excluded()),
            vec![fx.path("src/old/c.vhd"), fx.path("src/old/deep/d.vhd")]
        );
        assert_eq!(
            paths(inventory.analyzed()),
            vec![
                fx.path("src/a.vhd"),
                fx.path("src/older/e.vhd"),
                fx.path("src/sub/b.vhd")
            ]
        );
    }

    #[test]
    fn single_star_exclude_only_excludes_direct_children() {
        let fx = Fixture::new(&["src/old/c.vhd", "src/old/deep/d.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd']
lib.exclude = ['src/old/*']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/old/c.vhd")).status,
            fx.excluded(&[("lib", "src/**/*.vhd")], &[("lib", "src/old/*")])
        );
        // The pattern matches the folder `deep`, which does not exclude the files in it
        let report = status(&inventory, &fx.path("src/old/deep/d.vhd"));
        assert_eq!(report.status, fx.analyzed(&[("lib", "src/**/*.vhd")]));
        assert_eq!(
            report.hints,
            vec![Hint::ExcludedDirectory {
                directory: fx.path("src/old/deep"),
                hit: fx.hit("lib", "src/old/*"),
            }]
        );
    }

    #[test]
    fn excluding_a_folder_name_does_not_exclude_its_files() {
        let fx = Fixture::new(&["src/old/c.vhd", "src/old/deep/d.vhd", "src/a.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd']
lib.exclude = ['src/old']
",
        );
        for file in ["src/old/c.vhd", "src/old/deep/d.vhd"] {
            let report = status(&inventory, &fx.path(file));
            assert_eq!(
                report.status,
                fx.analyzed(&[("lib", "src/**/*.vhd")]),
                "{file}"
            );
            assert_eq!(
                report.hints,
                vec![Hint::ExcludedDirectory {
                    directory: fx.path("src/old"),
                    hit: fx.hit("lib", "src/old"),
                }],
                "{file}"
            );
        }
        assert_eq!(status(&inventory, &fx.path("src/a.vhd")).hints, vec![]);
        // Folders are not reported as excluded files
        assert_eq!(paths(inventory.excluded()), Vec::<PathBuf>::new());
    }

    #[test]
    fn non_recursive_include_does_not_reach_subfolders() {
        let fx = Fixture::new(&["src/a.vhd", "src/sub/b.vhd", "src/sub/deep/c.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("src/a.vhd")).status,
            fx.analyzed(&[("lib", "src/*.vhd")])
        );
        for file in ["src/sub/b.vhd", "src/sub/deep/c.vhd"] {
            assert_eq!(
                status(&inventory, &fx.path(file)),
                FileReport {
                    path: fx.path(file),
                    status: FileStatus::Unlisted,
                    hints: vec![Hint::ParentFolder {
                        directory: fx.path("src"),
                        hit: fx.hit("lib", "src/*.vhd"),
                    }],
                },
                "{file}"
            );
        }
    }

    #[test]
    fn subfolder_one_level_below_single_level_wildcard() {
        let fx = Fixture::new(&["src/x/a.vhd", "src/x/y/b.vhd", "src/c.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*/*.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("src/x/a.vhd")).status,
            fx.analyzed(&[("lib", "src/*/*.vhd")])
        );
        assert_eq!(
            status(&inventory, &fx.path("src/x/y/b.vhd")).hints,
            vec![Hint::ParentFolder {
                directory: fx.path("src/x"),
                hit: fx.hit("lib", "src/*/*.vhd"),
            }]
        );
        // Above the folders that the pattern reaches
        let report = status(&inventory, &fx.path("src/c.vhd"));
        assert_eq!(report.status, FileStatus::Unlisted);
        assert_eq!(
            report.hints,
            vec![Hint::PatternFolder {
                directory: fx.path("src"),
                hit: fx.hit("lib", "src/*/*.vhd"),
            }]
        );
    }

    #[test]
    fn file_deeper_than_the_pattern_reaches_without_included_folder_above() {
        // No folder above `c.vhd` contains an included file
        let fx = Fixture::new(&["fir/hdl/a.vhd", "fir/ip/x/y/c.vhd", "other/ip/d.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['fir/*/*.vhd', 'fir/hdl/a.vhd', 'nowhere/*.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("fir/ip/x/y/c.vhd")),
            FileReport {
                path: fx.path("fir/ip/x/y/c.vhd"),
                status: FileStatus::Unlisted,
                hints: vec![Hint::PatternFolder {
                    directory: fx.path("fir"),
                    hit: fx.hit("lib", "fir/*/*.vhd"),
                }],
            }
        );
        // A folder that no pattern covers
        assert_eq!(status(&inventory, &fx.path("other/ip/d.vhd")).hints, vec![]);
        let text = status(&inventory, &fx.path("fir/ip/x/y/c.vhd")).to_string();
        assert!(text.contains("each '*' matches exactly one folder level"));
    }

    #[test]
    fn pattern_folder_is_not_repeated_for_pattern_of_nearest_folder() {
        let fx = Fixture::new(&["src/a.vhd", "src/sub/b.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd', '*/x/*.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("src/sub/b.vhd")).hints,
            vec![
                Hint::ParentFolder {
                    directory: fx.path("src"),
                    hit: fx.hit("lib", "src/*.vhd"),
                },
                Hint::PatternFolder {
                    directory: fx.root.clone(),
                    hit: fx.hit("lib", "*/x/*.vhd"),
                }
            ]
        );
    }

    #[test]
    fn exclude_pattern_that_matches_nothing_is_hinted() {
        // The exclude is one folder level too deep for `tests/t.vhd`
        let fx = Fixture::new(&["fir/hdl/a.vhd", "fir/tests/t.vhd", "x/b.vhd", "doc/n.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
fir.files = ['fir/*/*.vhd']
fir.exclude = ['fir/tests/*/*.vhd', 'fir/gone.vhd', 'fir/hdl/nope*.vhd']
other.files = ['x/*.vhd', 'fir/hdl/a.vhd']
other.exclude = ['x/b.vhd']
third.files = ['x/b.vhd']
",
        );
        let unmatched = |pattern: &str| Hint::UnmatchedExclude {
            hit: fx.hit("fir", pattern),
        };
        let all = vec![
            unmatched("fir/tests/*/*.vhd"),
            unmatched("fir/gone.vhd"),
            unmatched("fir/hdl/nope*.vhd"),
        ];
        let report = status(&inventory, &fx.path("fir/tests/t.vhd"));
        assert_eq!(report.status, fx.analyzed(&[("fir", "fir/*/*.vhd")]));
        assert_eq!(report.hints, all);
        assert!(report
            .to_string()
            .contains("matches no file at all; each '*' matches exactly one folder level"));

        // Every file of the library gets the hint, once, also if another library includes it
        assert_eq!(status(&inventory, &fx.path("fir/hdl/a.vhd")).hints, all);
        // Not for files of libraries whose excludes all match, or that are not listed
        assert_eq!(status(&inventory, &fx.path("x/b.vhd")).hints, vec![]);
        assert_eq!(status(&inventory, &fx.path("doc/n.vhd")).hints, vec![]);
    }

    #[test]
    fn unlisted_file_next_to_included_files() {
        let fx = Fixture::new(&["src/a1.vhd", "src/b.vhd", "src/lit.vhd", "other/c.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/a*.vhd', 'src/lit.vhd']");
        // Only wildcard patterns are mentioned
        assert_eq!(
            status(&inventory, &fx.path("src/b.vhd")).hints,
            vec![Hint::SameFolder {
                hit: fx.hit("lib", "src/a*.vhd"),
            }]
        );
        let report = status(&inventory, &fx.path("other/c.vhd"));
        assert_eq!(report.status, FileStatus::Unlisted);
        assert_eq!(report.hints, vec![]);
    }

    #[test]
    fn file_in_two_libraries_excluded_in_one_is_analyzed() {
        let fx = Fixture::new(&["src/sub/a.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib1.files = ['src/**/*.vhd']
lib1.exclude = ['src/sub/*.vhd']
lib2.files = ['src/sub/a.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/sub/a.vhd")).status,
            FileStatus::Analyzed {
                libraries: vec![fx.hit("lib2", "src/sub/a.vhd")],
                excluded_by: vec![fx.hit("lib1", "src/sub/*.vhd")],
            }
        );
        assert_eq!(paths(inventory.analyzed()), vec![fx.path("src/sub/a.vhd")]);
        assert_eq!(paths(inventory.excluded()), Vec::<PathBuf>::new());
    }

    #[test]
    fn file_excluded_in_every_library_is_excluded() {
        let fx = Fixture::new(&["src/a.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib1.files = ['src/*.vhd']
lib1.exclude = ['src/a.vhd']
lib2.files = ['src/a.vhd']
lib2.exclude = ['src/a*']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/a.vhd")).status,
            fx.excluded(
                &[("lib1", "src/*.vhd"), ("lib2", "src/a.vhd")],
                &[("lib1", "src/a.vhd"), ("lib2", "src/a*")]
            )
        );
    }

    #[test]
    fn file_in_two_libraries_is_analyzed_in_both() {
        let fx = Fixture::new(&["src/a.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib2.files = ['src/a.vhd']
lib1.files = ['src/*.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/a.vhd")).status,
            fx.analyzed(&[("lib1", "src/*.vhd"), ("lib2", "src/a.vhd")])
        );
    }

    #[test]
    fn file_matched_only_by_exclude_pattern_is_excluded() {
        let fx = Fixture::new(&["src/a.vhd", "test/sub/tb.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/*.vhd']
lib.exclude = ['test/**/*.vhd']
",
        );
        let report = status(&inventory, &fx.path("test/sub/tb.vhd"));
        assert_eq!(report.status, fx.excluded(&[], &[("lib", "test/**/*.vhd")]));
        assert!(report.to_string().contains("no files pattern matches"));
    }

    #[test]
    fn unlisted_file_inside_and_outside_of_root() {
        let fx = Fixture::new(&["src/a.vhd", "doc/b.vhd", "../elsewhere/sub/c.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/a.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("doc/b.vhd")),
            FileReport {
                path: fx.path("doc/b.vhd"),
                status: FileStatus::Unlisted,
                hints: vec![],
            }
        );
        let outside = fx.base.join("elsewhere/sub/c.vhd");
        assert_eq!(
            status(&inventory, &outside),
            FileReport {
                path: outside.clone(),
                status: FileStatus::Unlisted,
                hints: vec![Hint::OutsideRoot {
                    root: fx.root.clone()
                }],
            }
        );
        // The same file, reached through the project folder
        assert_eq!(
            status(&inventory, &fx.path("../elsewhere/sub/c.vhd")).hints,
            vec![Hint::OutsideRoot {
                root: fx.root.clone()
            }]
        );
    }

    #[test]
    fn folder_with_name_starting_like_root_is_outside() {
        let fx = Fixture::new(&["a.vhd", "../proj2/b.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['a.vhd']");
        assert_eq!(
            status(&inventory, &fx.base.join("proj2/b.vhd")).hints,
            vec![Hint::OutsideRoot {
                root: fx.root.clone()
            }]
        );
    }

    #[test]
    fn listed_file_outside_of_root_is_analyzed() {
        let fx = Fixture::new(&["../vendor/sub/a.vhd"]);
        let pattern = fx.base.join("vendor/**/*.vhd");
        let inventory = fx.inventory(&format!(
            "[libraries]\nlib.files = ['{}']",
            pattern.to_str().unwrap()
        ));
        let report = status(&inventory, &fx.base.join("vendor/sub/a.vhd"));
        assert!(report.status.is_analyzed());
        assert_eq!(report.hints, vec![]);
    }

    #[cfg(unix)]
    #[test]
    fn pattern_with_parent_folder_is_known_under_another_path() {
        let fx = Fixture::new(&["../shared/sub/pkg.vhd"]);
        let toml = "[libraries]\nlib.files = ['../shared/**/*.vhd']";
        let inventory = fx.inventory(toml);
        let clean_path = fx.base.join("shared/sub/pkg.vhd");
        let known_as = fx.path("../shared/sub/pkg.vhd");

        let report = status(&inventory, &clean_path);
        assert_eq!(report.path, clean_path);
        assert_eq!(report.status, fx.analyzed(&[("lib", "../shared/**/*.vhd")]));
        assert_eq!(
            report.hints,
            vec![Hint::KnownAs {
                path: known_as.clone()
            }]
        );

        // The hint reflects how the project looks up files
        let project = Project::from_config(fx.config(toml), &mut NullMessages);
        assert!(project.get_source(&known_as).is_some());
        assert!(project.get_source(&clean_path).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn file_reached_through_symlink_is_known_under_another_path() {
        let fx = Fixture::new(&["real/sub/a.vhd", "real/sub/skip.vhd"]);
        std::os::unix::fs::symlink(fx.path("real"), fx.path("link")).unwrap();
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['link/**/*.vhd']
lib.exclude = ['link/sub/skip.vhd']
",
        );
        // Queried by the path of the configuration
        let report = status(&inventory, &fx.path("link/sub/a.vhd"));
        assert_eq!(report.status, fx.analyzed(&[("lib", "link/**/*.vhd")]));
        assert_eq!(report.hints, vec![]);

        // Queried by the real path
        let report = status(&inventory, &fx.path("real/sub/a.vhd"));
        assert_eq!(report.status, fx.analyzed(&[("lib", "link/**/*.vhd")]));
        assert_eq!(
            report.hints,
            vec![Hint::KnownAs {
                path: fx.path("link/sub/a.vhd")
            }]
        );
        let report = status(&inventory, &fx.path("real/sub/skip.vhd"));
        assert!(report.status.is_excluded());
        assert_eq!(
            report.hints,
            vec![Hint::KnownAs {
                path: fx.path("link/sub/skip.vhd")
            }]
        );
    }

    #[test]
    fn missing_file() {
        let fx = Fixture::new(&["src/a.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd']");
        assert_eq!(
            status(&inventory, &fx.path("src/sub/nope.vhd")),
            FileReport {
                path: fx.path("src/sub/nope.vhd"),
                status: FileStatus::Missing,
                hints: vec![],
            }
        );
    }

    #[test]
    fn unusual_extension_is_hinted() {
        let fx = Fixture::new(&["src/a.vhd", "src/b.txt", "src/c.vho"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vh?']");
        assert_eq!(
            status(&inventory, &fx.path("src/b.txt")).hints,
            vec![
                Hint::SameFolder {
                    hit: fx.hit("lib", "src/*.vh?")
                },
                Hint::Extension { extensions: exts() }
            ]
        );
        // No hint for files that are listed
        let report = status(&inventory, &fx.path("src/c.vho"));
        assert!(report.status.is_analyzed());
        assert_eq!(report.hints, vec![]);
    }

    #[test]
    fn file_of_replaced_library_definition() {
        let fx = Fixture::new(&["first/sub/a.vhd", "first/sub/x.vhd", "second/b.vhd"]);
        let first_toml = fx.path("first.toml");
        fs::write(
            &first_toml,
            "
[libraries]
lib.files = ['first/**/*.vhd']
lib.exclude = ['first/sub/x.vhd']
",
        )
        .unwrap();
        let second_toml = fx.path("second.toml");
        fs::write(&second_toml, "[libraries]\nlib.files = ['second/*.vhd']").unwrap();

        let mut config = Config::read_file_path(&first_toml).unwrap();
        config.append(
            &Config::read_file_path(&second_toml).unwrap(),
            &mut NullMessages,
        );
        let inventory = FileInventory::from_config(&config, Some(&fx.root));

        let mut shadowed = fx.hit("lib", "first/**/*.vhd");
        shadowed.config_file = Some(first_toml);
        assert_eq!(
            status(&inventory, &fx.path("first/sub/a.vhd")),
            FileReport {
                path: fx.path("first/sub/a.vhd"),
                status: FileStatus::Unlisted,
                hints: vec![Hint::ShadowedLibrary { hit: shadowed }],
            }
        );
        // Excluded by the replaced definition: nothing to report
        assert_eq!(
            status(&inventory, &fx.path("first/sub/x.vhd")).hints,
            vec![]
        );

        let mut hit = fx.hit("lib", "second/*.vhd");
        hit.config_file = Some(second_toml);
        assert_eq!(
            status(&inventory, &fx.path("second/b.vhd")).status,
            FileStatus::Analyzed {
                libraries: vec![hit],
                excluded_by: vec![]
            }
        );
        assert_eq!(paths(inventory.analyzed()), vec![fx.path("second/b.vhd")]);
    }

    #[test]
    fn third_party_flag_is_reported() {
        let fx = Fixture::new(&["a.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['a.vhd']
lib.is_third_party = true
",
        );
        let FileStatus::Analyzed { libraries, .. } = status(&inventory, &fx.path("a.vhd")).status
        else {
            panic!("expected analyzed file");
        };
        assert!(libraries[0].is_third_party);
    }

    #[test]
    fn scan_dir_reports_every_candidate_file_in_subfolders() {
        let fx = Fixture::new(&[
            "src/a.vhd",
            "src/old/b.vhd",
            "src/sub/c.vhdl",
            "src/sub/deep/D.VHD",
            "src/sub/deep/readme.md",
            "tb/e.vhd",
            "tb/f.vho",
            "other/g.vhd",
        ]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd', 'src/**/*.vhdl', 'tb/*.vho']
lib.exclude = ['src/old/*.vhd']
",
        );
        let reports = inventory.scan_dir(&fx.root, &exts());
        let summary: Vec<_> = reports
            .iter()
            .map(|r| {
                let status = match r.status {
                    FileStatus::Analyzed { .. } => "analyzed",
                    FileStatus::Excluded { .. } => "excluded",
                    FileStatus::Unlisted => "unlisted",
                    _ => "other",
                };
                (r.path.strip_prefix(&fx.root).unwrap().to_owned(), status)
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (PathBuf::from("other/g.vhd"), "unlisted"),
                (PathBuf::from("src/a.vhd"), "analyzed"),
                (PathBuf::from("src/old/b.vhd"), "excluded"),
                (PathBuf::from("src/sub/c.vhdl"), "analyzed"),
                // glob patterns are case sensitive
                (PathBuf::from("src/sub/deep/D.VHD"), "unlisted"),
                (PathBuf::from("tb/e.vhd"), "unlisted"),
            ]
        );

        // Scanning a subfolder only reports files below it
        assert_eq!(
            paths(inventory.scan_dir(&fx.path("src/sub"), &exts())),
            vec![fx.path("src/sub/c.vhdl"), fx.path("src/sub/deep/D.VHD")]
        );

        // Custom extensions replace the defaults; a leading dot is accepted
        let custom = vec![".vho".to_owned(), "md".to_owned()];
        let reports = inventory.scan_dir(&fx.root, &custom);
        assert_eq!(
            paths(reports.clone()),
            vec![fx.path("src/sub/deep/readme.md"), fx.path("tb/f.vho")]
        );
        assert!(reports[0].status.is_unlisted());
        assert!(reports[1].status.is_analyzed());
    }

    #[cfg(unix)]
    #[test]
    fn scan_dir_does_not_follow_folder_symlinks() {
        let fx = Fixture::new(&["src/a.vhd"]);
        std::os::unix::fs::symlink(&fx.root, fx.path("src/loop")).unwrap();
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd']");
        assert_eq!(
            paths(inventory.scan_dir(&fx.root, &exts())),
            vec![fx.path("src/a.vhd")]
        );
    }

    #[test]
    fn listed_path_that_cannot_be_read_is_a_load_failure() {
        // `src/*` also matches the folder `sub`, which cannot be read as a file
        let fx = Fixture::new(&["src/a.vhd", "src/sub/b.vhd"]);
        let toml = "[libraries]\nlib.files = ['src/*']";
        let mut inventory = fx.inventory(toml);
        let project = Project::from_config(fx.config(toml), &mut NullMessages);
        inventory.mark_load_failures(&project);

        assert_eq!(
            status(&inventory, &fx.path("src/a.vhd")).status,
            fx.analyzed(&[("lib", "src/*")])
        );
        assert_eq!(
            status(&inventory, &fx.path("src/sub")).status,
            FileStatus::LoadFailed {
                libraries: vec![fx.hit("lib", "src/*")]
            }
        );
        assert!(status(&inventory, &fx.path("src/sub/b.vhd"))
            .status
            .is_unlisted());
    }

    #[test]
    fn report_serializes_to_flat_json() {
        let fx = Fixture::new(&["src/a.vhd", "src/sub/b.vhd"]);
        let inventory = fx.inventory("[libraries]\nlib.files = ['src/*.vhd']");
        let json = serde_json::to_value(status(&inventory, &fx.path("src/a.vhd"))).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "path": clean(&fx.path("src/a.vhd")),
                "status": "analyzed",
                "libraries": [{
                    "library": "lib",
                    "pattern": fx.path("src/*.vhd"),
                    "config_file": null,
                    "is_third_party": false,
                }],
                "excluded_by": [],
                "hints": [],
            })
        );
        let json = serde_json::to_value(status(&inventory, &fx.path("src/sub/b.vhd"))).unwrap();
        assert_eq!(json["status"], "unlisted");
        assert_eq!(json["hints"][0]["hint"], "parent_folder");
        assert_eq!(
            json["hints"][0]["directory"],
            serde_json::json!(fx.path("src"))
        );
    }

    #[test]
    fn text_report_names_patterns() {
        let fx = Fixture::new(&["src/a.vhd", "src/old/b.vhd"]);
        let inventory = fx.inventory(
            "
[libraries]
lib.files = ['src/**/*.vhd']
lib.exclude = ['src/old/*.vhd']
",
        );
        assert_eq!(
            status(&inventory, &fx.path("src/old/b.vhd")).to_string(),
            format!(
                "{}: excluded\n  included by library 'lib' pattern '{}'\n  excluded by library 'lib' pattern '{}'\n",
                clean(&fx.path("src/old/b.vhd")).display(),
                fx.path("src/**/*.vhd").display(),
                fx.path("src/old/*.vhd").display(),
            )
        );
    }

    #[test]
    fn clean_resolves_parent_components() {
        assert_eq!(clean(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(clean(Path::new("/../a")), PathBuf::from("/a"));
        assert_eq!(clean(Path::new("../a/../../b")), PathBuf::from("../../b"));
    }
}
