use assert_cmd::{cargo, prelude::*};
use itertools::Itertools;
use predicates::prelude::*;
use std::error::Error;
use std::path::PathBuf;
use std::process::Command;
use vhdl_lang::{Config, MessagePrinter, Project, Severity};

#[test]
pub fn parses_example_project_without_errors() {
    let mut config = Config::default();
    let mut msg_printer = MessagePrinter::default();

    let mut vhdl_libraries_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    // Load the VHDL standard libraries
    vhdl_libraries_path.push("../vhdl_libraries/vhdl_ls.toml");
    config.append(
        &Config::read_file_path(&vhdl_libraries_path).expect("Failed to read config file"),
        &mut msg_printer,
    );

    // Load the configuration from the example project
    let mut config_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    config_path.push("../example_project/vhdl_ls.toml");
    config.append(
        &Config::read_file_path(&config_path).expect("Failed to read config file"),
        &mut msg_printer,
    );

    let severity_map = *config.severities();
    let mut project = Project::from_config(config, &mut msg_printer);
    project.enable_all_linters();

    let diagnostics = project.analyse();
    let diagnostics_with_errors = diagnostics
        .iter()
        .filter(|diag| severity_map[diag.code] == Some(Severity::Error))
        .collect_vec();
    if !diagnostics_with_errors.is_empty() {
        for diagnostic in diagnostics_with_errors {
            println!("{}", diagnostic.show(&severity_map).unwrap())
        }
        panic!("Found diagnostics with severity error in the example project");
    }
}

#[test]
fn unused_function_gets_detected() -> Result<(), Box<dyn Error>> {
    let mut cmd = Command::new(cargo::cargo_bin!("vhdl_lang"));

    cmd.arg("--config")
        .arg("tests/unused_declarations/vhdl_ls.toml")
        .arg("--libraries")
        .arg("../vhdl_libraries");
    cmd.assert().failure().stdout(predicate::str::contains(
        "error: Unused declaration of port 'baz' : inout",
    ));

    Ok(())
}

#[test]
fn invalid_config_is_an_error_not_a_panic() -> Result<(), Box<dyn Error>> {
    let mut cmd = Command::new(cargo::cargo_bin!("vhdl_lang"));

    cmd.arg("--config")
        .arg("tests/invalid_lint_code/vhdl_ls.toml")
        .arg("--libraries")
        .arg("../vhdl_libraries");
    cmd.assert()
        .code(2)
        .stderr(predicate::str::contains(
            "'no_such_code' is not a valid error code",
        ))
        .stderr(predicate::str::contains("panicked").not());

    Ok(())
}

/// A project in a temporary folder with analyzed, excluded and unlisted files in subfolders
fn file_report_project() -> tempfile::TempDir {
    let tempdir = tempfile::tempdir().unwrap();
    let root = tempdir.path();
    for file in [
        "src/top.vhd",
        "src/sub/deep/leaf.vhd",
        "src/old/legacy.vhd",
        "src/old/deep/legacy2.vhd",
        "tb/tb_top.vhd",
        "tb/sub/tb_leaf.vhd",
        "doc/notes.vhd",
    ] {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }
    std::fs::write(
        root.join("vhdl_ls.toml"),
        "
[libraries]
lib.files = ['src/**/*.vhd', 'tb/*.vhd']
lib.exclude = ['src/old/**/*.vhd']
",
    )
    .unwrap();
    tempdir
}

fn file_report_cmd(project: &tempfile::TempDir) -> Command {
    let mut cmd = Command::new(cargo::cargo_bin!("vhdl_lang"));
    cmd.arg("--config")
        .arg(project.path().join("vhdl_ls.toml"))
        .arg("--libraries")
        .arg("../vhdl_libraries");
    cmd
}

#[test]
fn list_analyzed_files() {
    let project = file_report_project();
    file_report_cmd(&project)
        .arg("--list-analyzed")
        .assert()
        .success()
        .stdout(
            predicate::str::contains("library 'lib': 3 analyzed")
                .and(predicate::str::contains("top.vhd"))
                .and(predicate::str::contains("leaf.vhd (pattern"))
                .and(predicate::str::contains("tb_top.vhd"))
                .and(predicate::str::contains("library 'std':"))
                .and(predicate::str::contains("legacy").not())
                .and(predicate::str::contains("tb_leaf.vhd").not())
                .and(predicate::str::contains("notes.vhd").not()),
        );
}

#[test]
fn list_excluded_files() {
    let project = file_report_project();
    file_report_cmd(&project)
        .arg("--list-excluded")
        .assert()
        .success()
        .stdout(
            predicate::str::contains("legacy.vhd: excluded")
                .and(predicate::str::contains("legacy2.vhd: excluded"))
                .and(predicate::str::contains(
                    "included by library 'lib' pattern",
                ))
                .and(predicate::str::contains(
                    "excluded by library 'lib' pattern",
                ))
                .and(predicate::str::contains("2 files excluded"))
                .and(predicate::str::contains("top.vhd").not()),
        );
}

#[test]
fn why_explains_single_files() {
    let project = file_report_project();
    let root = project.path();

    file_report_cmd(&project)
        .arg("--why")
        .arg(root.join("src/sub/deep/leaf.vhd"))
        .assert()
        .success()
        .stdout(predicate::str::contains("leaf.vhd: analyzed"));

    file_report_cmd(&project)
        .arg("--why")
        .arg(root.join("src/old/deep/legacy2.vhd"))
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("legacy2.vhd: excluded")
                .and(predicate::str::contains("old/**/*.vhd")),
        );

    file_report_cmd(&project)
        .arg("--why")
        .arg(root.join("tb/sub/tb_leaf.vhd"))
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("tb_leaf.vhd: not listed")
                .and(predicate::str::contains(
                    "'*' does not cross folder boundaries",
                ))
                .and(predicate::str::contains("outside project root").not()),
        );

    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join("x.vhd");
    std::fs::write(&outside_file, "").unwrap();
    file_report_cmd(&project)
        .arg("--why")
        .arg(&outside_file)
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("x.vhd: not listed")
                .and(predicate::str::contains("outside project root")),
        );

    file_report_cmd(&project)
        .arg("--why")
        .arg(root.join("src/nope.vhd"))
        .assert()
        .code(1)
        .stdout(predicate::str::contains("nope.vhd: does not exist"));
}

#[test]
fn why_lists_files_of_a_folder_that_are_neither_analyzed_nor_excluded() {
    let project = file_report_project();
    file_report_cmd(&project)
        .arg("--why")
        .arg(project.path())
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("3 analyzed, 2 excluded, 2 neither")
                .and(predicate::str::contains("tb_leaf.vhd: not listed"))
                .and(predicate::str::contains("notes.vhd: not listed"))
                .and(predicate::str::contains("legacy").not())
                .and(predicate::str::contains("top.vhd:").not()),
        );

    // A folder in which every file is analyzed or excluded
    file_report_cmd(&project)
        .arg("--why")
        .arg(project.path().join("src"))
        .assert()
        .success()
        .stdout(predicate::str::contains(
            "2 analyzed, 2 excluded, 0 neither",
        ));

    // Other extensions
    file_report_cmd(&project)
        .arg("--why")
        .arg(project.path())
        .args(["--ext", "toml"])
        .assert()
        .code(1)
        .stdout(
            predicate::str::contains("0 analyzed, 0 excluded, 1 neither")
                .and(predicate::str::contains("vhdl_ls.toml: not listed")),
        );
}

#[test]
fn file_reports_as_json() -> Result<(), Box<dyn Error>> {
    let project = file_report_project();
    let output = file_report_cmd(&project)
        .arg("--list-analyzed")
        .arg("--list-excluded")
        .arg("--why")
        .arg(project.path())
        .arg("--why")
        .arg(project.path().join("src/top.vhd"))
        .arg("--json")
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    let json: serde_json::Value = serde_json::from_slice(&output.stdout)?;

    let names = |files: &serde_json::Value| -> Vec<String> {
        files
            .as_array()
            .unwrap()
            .iter()
            .map(|file| {
                let path = PathBuf::from(file["path"].as_str().unwrap());
                path.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect()
    };
    let analyzed = names(&json["analyzed"]);
    for file in ["top.vhd", "leaf.vhd", "tb_top.vhd", "standard.vhd"] {
        assert!(analyzed.contains(&file.to_owned()), "{file}");
    }
    assert!(!analyzed.contains(&"legacy.vhd".to_owned()));
    assert_eq!(names(&json["excluded"]), vec!["legacy2.vhd", "legacy.vhd"]);
    assert_eq!(json["excluded"][0]["status"], "excluded");

    let folder = &json["why"][0];
    assert_eq!(folder["analyzed"], 3);
    assert_eq!(folder["excluded"], 2);
    assert_eq!(names(&folder["unlisted"]), vec!["notes.vhd", "tb_leaf.vhd"]);
    assert_eq!(json["why"][1]["status"], "analyzed");
    assert_eq!(json["why"][1]["libraries"][0]["library"], "lib");
    Ok(())
}

#[test]
fn file_report_options_require_config() {
    Command::new(cargo::cargo_bin!("vhdl_lang"))
        .args(["--format", "x.vhd", "--list-analyzed"])
        .assert()
        .failure();
}
