//! Runs the `sift` binary against small workspaces.

// The lint checks each test crate against all of the package's dependencies.
#![allow(unused_crate_dependencies)]

use std::io::BufRead;
use std::io::BufReader;
use std::io::Read;
use std::path::Path;
use std::process::Command;
use std::process::Output;
use std::process::Stdio;
use tempfile::TempDir;

const ROOT_MANIFEST: (&str, &str) = ("package.json", r#"{ "workspaces": ["app"] }"#);
const APP_MANIFEST: (&str, &str) = (
    "app/package.json",
    r#"{ "name": "app", "main": "src/main.ts" }"#,
);

fn workspace(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, text) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    dir
}

/// A workspace whose only finding is that nothing reaches `app/src/job.ts`.
fn workspace_with_job(config: Option<(&str, &str)>) -> TempDir {
    let mut files = vec![
        ROOT_MANIFEST,
        APP_MANIFEST,
        ("app/src/main.ts", "console.log(1);\n"),
        ("app/src/job.ts", "console.log(2);\n"),
    ];
    files.extend(config);
    workspace(&files)
}

fn sift(current_dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sift"));
    command.current_dir(current_dir);
    command
}

fn native(path: &str) -> String {
    path.replace('/', std::path::MAIN_SEPARATOR_STR)
}

fn job_report() -> String {
    format!("Unused files (1)\n  {}\n\n", native("app/src/job.ts"))
}

#[track_caller]
fn assert_output(output: &Output, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(String::from_utf8_lossy(&output.stderr), stderr);
    assert_eq!(String::from_utf8_lossy(&output.stdout), stdout);
    assert_eq!(output.status.code(), Some(code));
}

/// Asserts an error whose message starts with `message`.
#[track_caller]
fn assert_error(output: &Output, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.starts_with(&format!("error: {message}")), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert_eq!(output.status.code(), Some(2));
}

#[test]
fn a_clean_workspace_prints_nothing() {
    let dir = workspace(&[
        ROOT_MANIFEST,
        APP_MANIFEST,
        ("app/src/main.ts", "console.log(1);\n"),
    ]);

    assert_output(&sift(dir.path()).output().unwrap(), 0, "", "");
}

#[test]
fn every_kind_of_finding_has_a_section() {
    let dir = workspace(&[
        ROOT_MANIFEST,
        (
            "app/package.json",
            r#"{ "name": "app", "main": "src/main.ts", "dependencies": { "left-pad": "1.0.0" } }"#,
        ),
        (
            "app/src/main.ts",
            "import { used } from \"./util\";\nimport \"./gone\";\nimport \"zod\";\nused();\n",
        ),
        (
            "app/src/util.ts",
            "export function used() {}\nexport const first = 1;\nexport const second = 2;\n",
        ),
        ("app/src/orphan.ts", "console.log(1);\n"),
        ("node_modules/left-pad/package.json", "{}"),
    ]);

    let main = native("app/src/main.ts");
    let util = native("app/src/util.ts");
    let orphan = native("app/src/orphan.ts");
    let manifest = native("app/package.json");
    let expected = format!(
        "Unused files (1)
  {orphan}

Unused exports (2)
  {util}:2  first
  {util}:3  second

Unused dependencies (1)
  {manifest}:1  left-pad

Unlisted dependencies (1)
  {main}:3  zod

Unresolved imports (1)
  {main}:2  ./gone

"
    );
    assert_output(&sift(dir.path()).output().unwrap(), 1, &expected, "");
}

#[test]
fn missing_dependencies_are_warned_about_on_stderr() {
    let dir = workspace(&[
        ROOT_MANIFEST,
        (
            "app/package.json",
            r#"{ "name": "app", "main": "src/main.ts", "dependencies": { "left-pad": "1.0.0" } }"#,
        ),
        ("app/src/main.ts", "import \"left-pad\";\n"),
    ]);

    let warning = "warning: 1 declared dependency is not installed, so uses of its commands in scripts may be missed: left-pad\n";
    assert_output(&sift(dir.path()).output().unwrap(), 0, "", warning);
}

#[test]
fn root_selects_the_workspace() {
    let dir = workspace_with_job(None);
    let elsewhere = tempfile::tempdir().unwrap();

    let output = sift(elsewhere.path())
        .arg("--root")
        .arg(dir.path())
        .output()
        .unwrap();
    assert_output(&output, 1, &job_report(), "");

    assert_error(&sift(elsewhere.path()).output().unwrap(), "reading ");
}

#[test]
fn the_config_defaults_to_the_one_in_the_root() {
    let dir = workspace_with_job(Some((
        "sift.toml",
        "[package.app]\nentries = [\"src/job.ts\"]\n",
    )));
    let elsewhere = tempfile::tempdir().unwrap();

    let output = sift(elsewhere.path())
        .arg("--root")
        .arg(dir.path())
        .output()
        .unwrap();
    assert_output(&output, 0, "", "");
}

#[test]
fn config_replaces_the_one_in_the_root() {
    let dir = workspace_with_job(Some(("sift.toml", "[package.missing]\n")));
    std::fs::write(
        dir.path().join("other.toml"),
        "[package.app]\nentries = [\"src/job.ts\"]\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("empty.toml"), "").unwrap();

    let run = |config| {
        sift(dir.path())
            .args(["--config", config])
            .output()
            .unwrap()
    };
    assert_output(&run("other.toml"), 0, "", "");
    assert_output(&run("empty.toml"), 1, &job_report(), "");
}

#[test]
fn a_config_named_explicitly_must_exist() {
    let dir = workspace_with_job(None);

    let output = sift(dir.path())
        .args(["--config", "nope.toml"])
        .output()
        .unwrap();
    assert_error(&output, "reading nope.toml: ");
}

#[test]
fn config_errors_name_the_config_file() {
    for (config, problem) in [
        (
            "[package.zz]\n",
            " names package \"zz\", which is not in the workspace\n",
        ),
        (
            "[package.app]\nentries = [\"src/gone.ts\"]\n",
            ": entry \"src/gone.ts\" not found in ",
        ),
    ] {
        let dir = workspace_with_job(Some(("other.toml", config)));
        let output = sift(dir.path())
            .args(["--config", "other.toml"])
            .output()
            .unwrap();
        assert_error(&output, &format!("other.toml{problem}"));

        let dir = workspace_with_job(Some(("sift.toml", config)));
        let output = sift(dir.path()).output().unwrap();
        let path = Path::new(".").join("sift.toml");
        assert_error(&output, &format!("{}{problem}", path.display()));
    }
}

#[test]
fn an_unknown_argument_is_an_error() {
    let dir = workspace_with_job(None);

    let output = sift(dir.path()).arg("--nope").output().unwrap();
    assert_error(&output, "unexpected argument '--nope'");
}

#[test]
fn closing_the_output_early_is_not_an_error() {
    // Several times the capacity of a pipe, which is 64 KiB on Linux and macOS.
    let exports: String = (0..10_000)
        .map(|i| format!("export const an_export_that_nothing_imports_{i} = 1;\n"))
        .collect();
    let dir = workspace(&[ROOT_MANIFEST, APP_MANIFEST, ("app/src/main.ts", &exports)]);

    let mut child = sift(dir.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line, "Unused exports (10000)\n");

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "");
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[cfg(target_os = "linux")]
#[test]
fn failing_to_write_the_report_is_an_error() {
    let dir = workspace_with_job(None);
    let full = std::fs::File::options()
        .write(true)
        .open("/dev/full")
        .unwrap();

    let output = sift(dir.path()).stdout(full).output().unwrap();
    assert_error(&output, "writing the report: ");
}
