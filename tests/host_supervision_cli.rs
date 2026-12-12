#![cfg(all(windows, target_pointer_width = "64"))]

use std::{path::PathBuf, process::Command, sync::atomic::AtomicBool, time::Duration};

use runanvil::process::{ProcessSpec, Termination, execute};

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

#[test]
fn cli_streams_native_output_under_an_existing_job() {
    let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let result = execute(
        ProcessSpec {
            program: PathBuf::from(EXE),
            args: [
                "--root",
                env!("CARGO_MANIFEST_DIR"),
                "exec",
                "--host-supervised",
                "--",
                "echo",
                "中文 output",
            ]
            .map(Into::into)
            .to_vec(),
            bundle_dir: Some(cwd.clone()),
            cwd,
            fastsh_root: None,
            inherit_stdin: false,
            timeout: Duration::from_secs(5),
            output_limit: 4096,
        },
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(result.termination, Termination::Exited);
    assert_eq!(result.exit_code, Some(0), "{result:?}");
    assert_eq!(result.stdout, "中文 output\n".as_bytes());
    assert!(result.stderr.is_empty());
    assert!(result.capture_complete);
}
