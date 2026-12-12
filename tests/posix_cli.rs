//! Unix script tests run against the compiled CLI and the system /bin/sh.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;

use runanvil::runtime::{RunRequest, Runtime};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const CLI: &str = env!("CARGO_BIN_EXE_runanvil");

#[test]
fn cli_requires_an_explicit_dialect_or_a_trusted_server() {
    for (args, status) in [
        (vec!["run", "--", "echo missing-dialect"], 2),
        (
            vec![
                "run",
                "--dialect",
                "posix-subset",
                "--",
                "echo wrong-dialect",
            ],
            2,
        ),
        (vec!["exec", "--", "sh", "-c", "echo invalid-argv"], 125),
        (vec!["--root", ".", "serve", "stdio", "--allow-scripts"], 2),
        (
            vec!["serve", "stdio", "--allow-scripts", "--allow-execution"],
            125,
        ),
        (
            vec![
                "--root",
                ".",
                "run",
                "--cwd",
                "..",
                "--dialect",
                "posix",
                "--",
                "echo outside",
            ],
            125,
        ),
    ] {
        let out = Command::new(CLI)
            .args(&args)
            .stdin(Stdio::null())
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(status), "{args:?}");
        assert!(out.stdout.is_empty());
    }
}

#[test]
fn embedding_requires_explicit_script_permission_and_keeps_stdin_closed() {
    let runtime = Runtime::open(None, None).unwrap();
    let request =
        || serde_json::from_value::<RunRequest>(json!({"script":"printf ready"})).unwrap();
    let cancel = AtomicBool::new(false);

    assert!(!runtime.scripts_enabled());
    assert_eq!(
        runtime.execute(request(), &cancel).unwrap_err().code,
        "scripts_disabled"
    );
    let runtime = runtime.with_posix_scripts();
    assert!(runtime.scripts_enabled());
    assert_eq!(
        runtime
            .execute_with_stdin(request(), &cancel)
            .unwrap_err()
            .code,
        "unsupported_stdin"
    );
    assert_eq!(
        runtime
            .execute(request(), &cancel)
            .unwrap()
            .stdout_text
            .as_deref(),
        Some("ready")
    );
}

#[test]
fn shell_preserves_syntax_pipelines_and_exit_status_without_components() {
    let run = |script: &str| {
        let out = Command::new(CLI)
            .args(["run", "--dialect", "posix", "--json", "--", script])
            .env("PATH", "")
            .output()
            .unwrap();
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result["backend"], "sh");
        assert_eq!(result["exitCodeScope"], "shell");
        assert_eq!(result["exitCode"], out.status.code().unwrap());
        assert_eq!(result["captureComplete"], true);
        result
    };
    let success = run("cat <<'END' | tr a-z A-Z\nliteral $0\nEND\nprintf '%s:%s' \"$0\" \"$#\"");
    assert_eq!(success["stdoutText"], "LITERAL $0\nrunanvil:0");
    assert_eq!(success["exitCode"], 0);
    let failure = run("printf 'error' >&2; exit 23");
    assert_eq!(failure["exitCode"], 23);
    assert_eq!(failure["stderrText"], "error");
    assert_eq!(run("exit 255")["exitCode"], 255);
    let invalid = "if true; then";
    let shell = Command::new("/bin/sh")
        .args(["-c", "--", invalid, "runanvil"])
        .output()
        .unwrap();
    let syntax = run(invalid);
    assert!(!shell.status.success());
    assert_eq!(syntax["exitCode"], shell.status.code().unwrap());
    assert!(!syntax["stderrText"].as_str().unwrap().is_empty());
}

#[test]
fn verified_paths_are_data_and_never_extend_the_search_path() {
    let path = std::env::temp_dir().join(format!("runanvil ' $tool\n{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let helper = path.join("rg");
    let source = b"#!/bin/sh\nprintf 'verified:%s:%s:%s' \"$#\" \"$1\" \"$2\"\n";
    fs::write(&helper, source).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let caps = Runtime::open(None, None).unwrap().capabilities();
    let manifest = path.join("manifest.json");
    fs::write(
        &manifest,
        json!({
            "schemaVersion": 1,
            "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
            "ripgrep": {
                "version": caps["components"]["ripgrep"]["testedVersion"],
                "sha256": format!("{:x}", Sha256::digest(source))
            }
        })
        .to_string(),
    )
    .unwrap();
    let run = || {
        Command::new(CLI)
            .env("PATH", &path)
            .arg("--components")
            .arg(&path)
            .args([
                "run",
                "--dialect",
                "posix",
                "--",
                r#"printf '%s;%s;%s;' "$PATH" "$0" "$#"; rg "a'b" "x y" ''"#,
            ])
            .output()
            .unwrap()
    };
    let result = run();
    fs::write(&helper, b"changed").unwrap();
    let rejected = run();
    fs::remove_file(&manifest).unwrap();
    fs::remove_file(&helper).unwrap();
    fs::remove_dir(&path).unwrap();

    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(
        result.stdout,
        b"/usr/bin:/bin;runanvil;0;verified:3:a'b:x y"
    );
    assert_eq!(rejected.status.code(), Some(125));
    assert!(rejected.stdout.is_empty());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("component_invalid"));
}
