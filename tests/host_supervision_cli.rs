#![cfg(all(windows, target_pointer_width = "64"))]

use std::{path::PathBuf, process::Command, sync::atomic::AtomicBool, time::Duration};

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
    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    execute(
        ProcessSpec {
            program: PathBuf::from(EXE),
            args: [
                "--root",
                env!("CARGO_MANIFEST_DIR"),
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
fn host_streaming_rejects_file_limits_instead_of_forwarding_unbounded_results() {
    let result = hosted(&["files", "--limit", "1"]);
    assert_eq!(result.termination, Termination::Exited);
    assert_eq!(result.exit_code, Some(125), "{result:?}");
    assert!(result.stdout.is_empty());
    assert!(String::from_utf8_lossy(&result.stderr).contains("requires captured execution"));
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
