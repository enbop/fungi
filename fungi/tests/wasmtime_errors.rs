#![cfg(feature = "wasi")]

use std::{fs, process::Command};

#[test]
fn task_import_requires_explicit_run_flag() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("parent.wat");
    fs::write(
        &path,
        r#"(component
        (import "fungi:runtime/tasks@0.1.0" (instance (export "task" (type (sub resource)))))
        (core module $m (func (export "run") (result i32) i32.const 0))
        (core instance $i (instantiate $m))
        (func $run (result (result)) (canon lift (core func $i "run")))
        (instance (export "wasi:cli/run@0.2.0") (export "run" (func $run)))
    )"#,
    )
    .unwrap();
    let run = |before: &[&str], after: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fungi"))
            .args(["run", "-Ccache=n"])
            .args(before)
            .arg(&path)
            .args(after)
            .output()
            .unwrap()
    };
    for args in [&[][..], &["--tasks"][..]] {
        let denied = run(&[], args);
        assert!(!denied.status.success());
        assert!(String::from_utf8_lossy(&denied.stderr).contains("fungi:runtime/tasks"));
    }
    let allowed = run(&["--tasks"], &[]);
    assert!(
        allowed.status.success(),
        "{}",
        String::from_utf8_lossy(&allowed.stderr)
    );
}

#[test]
fn run_preserves_missing_command_export_and_import_causes() {
    let temp = tempfile::TempDir::new().unwrap();
    for (name, wat, cause) in [
        ("non-command", "(component)", "wasi:cli/run@"),
        (
            "missing-import",
            r#"(module (import "missing" "function" (func)) (func (export "_start")))"#,
            "unknown import: missing::function has not been defined",
        ),
    ] {
        let path = temp.path().join(format!("{name}.wat"));
        fs::write(&path, wat).unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_fungi"))
            .args(["run", "-Ccache=n"])
            .arg(&path)
            .current_dir(temp.path())
            .output()
            .unwrap();
        assert!(!output.status.success());
        let stderr = String::from_utf8_lossy(&output.stderr).replace('`', "");
        assert!(stderr.contains("failed to run main module"), "{stderr}");
        assert!(stderr.contains(cause), "{stderr}");
    }
}
