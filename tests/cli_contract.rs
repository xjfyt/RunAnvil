use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::Value;

const CLI: &str = env!("CARGO_BIN_EXE_runanvil");
static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let name = format!(
            "runanvil-cli-{}-{}",
            std::process::id(),
            NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
        );
        let path = std::env::temp_dir().join(name);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn native_argv_preserves_unicode_and_literal_shell_characters() {
    let output = Command::new(CLI)
        .args([
            "exec",
            "--",
            "echo",
            "文字 with spaces",
            "$HOME",
            "a|b",
            "x&&y",
        ])
        .output()
        .unwrap();

    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        "文字 with spaces $HOME a|b x&&y\n".as_bytes()
    );
    assert!(output.stderr.is_empty());
}

#[test]
fn json_retains_non_utf8_boundary_bytes_and_reports_truncation() {
    let output = Command::new(CLI)
        .args([
            "exec",
            "--json",
            "--max-output-bytes",
            "1",
            "--",
            "echo",
            "中",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());

    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["stdoutBase64"], "5A==");
    assert!(result["stdoutText"].is_null());
    assert_eq!(result["stdoutTruncated"], true);
    assert_eq!(result["captureComplete"], true);
    assert_eq!(result["exitCode"], 0);
}

#[test]
fn raw_output_truncation_returns_adapter_failure() {
    let output = Command::new(CLI)
        .args(["exec", "--max-output-bytes", "1", "--", "echo", "abc"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert_eq!(output.stdout, b"a");
    assert!(String::from_utf8_lossy(&output.stderr).contains("capture incomplete"));
}

#[test]
fn root_rejects_cwd_outside_the_selected_directory() {
    let root = Fixture::new();
    let outside = Fixture::new();
    let output = Command::new(CLI)
        .arg("--root")
        .arg(root.path())
        .args(["exec", "--cwd"])
        .arg(outside.path())
        .args(["--", "echo", "must not run"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cwd_outside_root"));
}

#[test]
fn serve_accepts_root_in_either_global_flag_position() {
    let root = Fixture::new();
    for before in [true, false] {
        let mut cli = Command::new(CLI);
        if before {
            cli.arg("--root").arg(root.path());
        }
        cli.args(["serve", "stdio", "--allow-execution"]);
        if !before {
            cli.arg("--root").arg(root.path());
        }
        let output = cli.stdin(Stdio::null()).output().unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
    }

    let refused = Command::new(CLI)
        .args(["serve", "stdio", "--allow-execution"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(refused.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("requires --root"));
}

#[test]
fn argv_unregistered_command_does_not_resolve_in_path() {
    let output = Command::new(CLI)
        .args(["exec", "--", "runanvilabsentfixture"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown_command"));
}

#[cfg(all(windows, target_pointer_width = "64"))]
#[test]
fn staged_component_with_unmatched_digest_is_refused_before_discovery() {
    let dir = Fixture::new();
    let program = dir.path().join("coreutils.exe");
    let manifest = dir.path().join("manifest.json");
    fs::write(&program, b"component digest fixture").unwrap();
    let lock = serde_json::json!({
        "schemaVersion": 1,
        "platform": format!("windows-{}", std::env::consts::ARCH),
        "coreutils": {"version": "2026.9.3", "sha256": "0".repeat(64)},
        "coreutilsAliases": [],
    });
    fs::write(&manifest, lock.to_string()).unwrap();

    let output = Command::new(CLI)
        .arg("--components")
        .arg(dir.path())
        .arg("capabilities")
        .output()
        .unwrap();
    fs::remove_file(&manifest).unwrap();
    fs::remove_file(&program).unwrap();

    assert_eq!(output.status.code(), Some(125));
    assert!(output.stdout.is_empty());
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(message.contains("component_invalid"));
    assert!(message.contains("SHA-256"));
}
