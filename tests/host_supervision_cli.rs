#![cfg(all(windows, target_pointer_width = "64"))]

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::AtomicBool,
    time::Duration,
};

use runanvil::process::{ProcessOutput, ProcessSpec, Termination, execute};

const EXE: &str = env!("CARGO_BIN_EXE_runanvil");

#[test]
fn host_supervised_exec_rejects_missing_root_and_locally_owned_io_settings() {
    let missing_root = Command::new(EXE)
        .args(["exec", "--host-supervised", "--", "echo", "sentinel"])
        .output()
        .unwrap();
    assert_eq!(missing_root.status.code(), Some(125));
    assert!(missing_root.stdout.is_empty());
    assert!(String::from_utf8_lossy(&missing_root.stderr).contains("requires --root"));

    for flag in [
        &["--stdin"][..],
        &["--json"][..],
        &["--timeout-ms", "1"][..],
        &["--max-output-bytes", "1"][..],
    ] {
        let result = Command::new(EXE)
            .args([
                "--root",
                env!("CARGO_MANIFEST_DIR"),
                "exec",
                "--host-supervised",
            ])
            .args(flag)
            .args(["--", "echo", "sentinel"])
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{result:?}");
        assert!(result.stdout.is_empty(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("cannot be used with"));
    }
}

fn hosted(args: &[&str]) -> ProcessOutput {
    hosted_in(Path::new(env!("CARGO_MANIFEST_DIR")), args, Path::new(EXE))
}

fn hosted_in(root: &Path, args: &[&str], exe: &Path) -> ProcessOutput {
    let cwd = root.to_owned();
    execute(
        ProcessSpec {
            program: exe.to_owned(),
            args: [
                "--root",
                root.to_str().unwrap(),
                "exec",
                "--host-supervised",
                "--",
            ]
            .into_iter()
            .chain(args.iter().copied())
            .map(Into::into)
            .collect(),
            bundle_dir: Some(cwd.clone()),
            cwd,
            fastsh_root: None,
            inherit_stdin: false,
            timeout: Duration::from_secs(5),
            output_limit: 4096,
        },
        &AtomicBool::new(false),
    )
    .unwrap()
}

#[test]
fn host_streaming_rejects_invalid_file_limits() {
    let result = hosted(&["files", "--limit", "0"]);
    assert_eq!(result.termination, Termination::Exited);
    assert_eq!(result.exit_code, Some(125), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("files --limit"));
}

#[test]
fn cli_streams_native_output_under_an_existing_job() {
    let result = hosted(&["echo", "中文 output"]);
    assert_eq!(result.termination, Termination::Exited);
    assert_eq!(result.exit_code, Some(0), "{result:?}");
    assert_eq!(result.stdout, "中文 output\n".as_bytes());
    assert!(result.stderr.is_empty());
    assert!(result.capture_complete);
}

#[test]
#[ignore = "set RUNANVIL_TEST_EXE to the extracted Windows executable"]
fn hosted_cli_with_verified_ripgrep_preserves_order_delimiters_and_exit_codes() {
    let exe = PathBuf::from(std::env::var_os("RUNANVIL_TEST_EXE").unwrap());
    assert!(exe.is_absolute() && exe.is_file());
    struct Fixture(PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    let path = std::env::temp_dir().join(format!("runanvil-host-list-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let root = Fixture(path);
    let src = root.0.join("src");
    fs::create_dir(&src).unwrap();
    for name in ["a 中文.rs", "b.rs", "a.txt"] {
        fs::write(src.join(name), []).unwrap();
    }
    // Exercise a real broken pipe: the remaining output exceeds the pipe capacity.
    for index in 0..256 {
        fs::write(src.join(format!("z{index:03}-{}.rs", "x".repeat(80))), []).unwrap();
    }
    let list = |args: &[&str]| {
        let mut argv = vec!["files", "--no-ignore", "--max-depth", "1", "--sort", "path"];
        argv.extend_from_slice(args);
        hosted_in(&root.0, &argv, &exe)
    };
    for null in [false, true] {
        let mut args = vec!["--limit", "2", "--ext", "rs"];
        if null {
            args.push("--null");
        }
        args.push("src");
        let result = list(&args);
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(result.capture_complete && result.stderr.is_empty());
        let sep = if null { '\0' } else { '\n' };
        assert_eq!(
            result.stdout,
            format!("src/a 中文.rs{sep}src/b.rs{sep}").as_bytes()
        );
    }
    let short = list(&["--limit", "3", "--glob", "b.rs", "src"]);
    assert_eq!(short.exit_code, Some(0), "{short:?}");
    assert_eq!(short.stdout, b"src/b.rs\n");
    let none = list(&["--limit", "1", "--ext", "nosuchextension", "src"]);
    assert_eq!(none.exit_code, Some(1), "{none:?}");
    assert!(none.stdout.is_empty() && none.stderr.is_empty());
    let error = list(&["--limit", "1", "not-a-directory-fixture"]);
    assert_eq!(error.exit_code, Some(2), "{error:?}");
    assert!(error.stdout.is_empty() && !error.stderr.is_empty());
}
