use std::process::Command;

const EXE: &str = env!("CARGO_BIN_EXE_runanvil");
const ROOT: &str = env!("CARGO_MANIFEST_DIR");
const SERVE: [&str; 3] = ["serve", "supervised", "--allow-execution"];

#[test]
fn supervised_requires_a_root_explicit_authorization_and_no_fallback() {
    for args in [
        &["serve", "supervised"][..],
        &SERVE,
        &[
            "--root",
            ROOT,
            "serve",
            "supervised",
            "--allow-execution",
            "--allow-fallback",
        ],
    ] {
        let out = Command::new(EXE).args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{out:?}");
        assert!(out.stdout.is_empty() && !out.stderr.is_empty(), "{out:?}");
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
#[test]
fn unsupported_platforms_cannot_start_a_supervised_session() {
    let out = Command::new(EXE)
        .args(["--root", ROOT])
        .args(SERVE)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("64-bit Windows"));
}

#[cfg(all(windows, target_pointer_width = "64"))]
mod windows {
    use std::{
        fs, io::Write, path::PathBuf, process::Stdio, sync::atomic::AtomicBool, time::Duration,
    };

    use base64::{Engine, engine::general_purpose::STANDARD};
    use runanvil::process::{ProcessSpec, Termination, execute};
    use serde_json::{Value, json};

    use super::*;

    // Place the CLI under the same Job implementation used by one-shot tests.
    // A separate fixture process supplies piped stdin without changing the test runner's handles.
    fn check(case: &str, requests: &[&[&str]]) {
        let mut fixture = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "windows::service_fixture",
                "--nocapture",
            ])
            .env("RUNANVIL_SERVICE_FIXTURE", case)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdin = fixture.stdin.take().unwrap();
        for (index, argv) in requests.iter().enumerate() {
            writeln!(stdin, "{}", json!({"id":index + 1,"argv":argv})).unwrap();
        }
        drop(stdin);
        let result = fixture.wait_with_output().unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(
            String::from_utf8_lossy(&result.stdout).contains("1 passed"),
            "{result:?}"
        );
    }

    #[test]
    fn host_eof_preserves_output_and_the_last_backend_status() {
        check("idle", &[]);
        check(
            "workers",
            &[
                &["outline", "--symbols", "--limit", "1", "src/main.rs"],
                &["slice", "--batch", "-C", "0", "src/main.rs:1-300"],
                &["diff", "--smart", "src/main.rs", "src/main.rs"],
                &["diff", "--smart", "missing.file", "src/main.rs"],
            ],
        );
        check(
            "invalid",
            &[
                &["echo", "forbidden"],
                &["outline", "--symbols", "src/main.rs"],
            ],
        );
    }

    #[test]
    #[ignore = "set RUNANVIL_TEST_EXE to the extracted Windows executable"]
    fn packaged_backends_preserve_limits_quiet_mode_and_no_matches() {
        check(
            "package",
            &[
                &[
                    "files",
                    "--no-ignore",
                    "--max-depth",
                    "1",
                    "--sort",
                    "path",
                    "--limit",
                    "1",
                    "--ext",
                    "rs",
                    "src",
                ],
                &[
                    "files",
                    "--no-ignore",
                    "--max-depth",
                    "1",
                    "--quiet",
                    "--ext",
                    "rs",
                    "src",
                ],
                &["compact", "fixture.log"],
                &[
                    "files",
                    "--no-ignore",
                    "--max-depth",
                    "1",
                    "--limit",
                    "2",
                    "--ext",
                    "nosuchext",
                    "src",
                ],
            ],
        );
    }

    #[test]
    #[ignore = "invoked with dedicated stdin by the Windows Job tests"]
    fn service_fixture() {
        let case = std::env::var("RUNANVIL_SERVICE_FIXTURE").unwrap();
        let program = if case == "package" {
            PathBuf::from(std::env::var_os("RUNANVIL_TEST_EXE").unwrap())
        } else {
            PathBuf::from(EXE)
        };
        assert!(program.is_absolute() && program.is_file());
        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("runanvil-service-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let root = Fixture(root);
        let src = root.0.join("src");
        fs::create_dir(&src).unwrap();
        fs::write(
            src.join("main.rs"),
            format!(
                "fn main() {{}}\n{}",
                "// long line for an oversized reply\n".repeat(300)
            ),
        )
        .unwrap();
        if case == "package" {
            fs::write(root.0.join("fixture.log"), "marker\n").unwrap();
            fs::write(src.join("a 中文.rs"), "").unwrap();
            // There must be more than a pipe's worth of output after the first result.
            for i in 0..200 {
                fs::write(src.join(format!("z{i:03}-{}.rs", "x".repeat(80))), "").unwrap();
            }
        }
        let mut args = vec!["--root".into(), root.0.clone().into_os_string()];
        args.extend(SERVE.map(Into::into));
        let result = execute(
            ProcessSpec {
                program,
                args,
                cwd: root.0.clone(),
                bundle_dir: None,
                fastsh_root: None,
                inherit_stdin: true,
                timeout: Duration::from_secs(10),
                output_limit: 256 * 1024,
            },
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(result.termination, Termination::Exited, "{result:?}");
        assert!(
            result.capture_complete && result.stderr.is_empty(),
            "{result:?}"
        );
        let frames: Vec<Value> = std::str::from_utf8(&result.stdout)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            frames[0],
            json!({"type":"ready","version":1,"profile":"workspace-readonly"})
        );
        if case == "invalid" {
            assert_eq!(result.exit_code, Some(125));
            assert_eq!(frames.len(), 2);
            assert_eq!(frames[1]["type"], "error");
            assert_eq!(frames[1]["id"], 1);
            return;
        }
        let mut statuses = Vec::new();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        for frame in &frames[1..] {
            assert_eq!(frame["id"], statuses.len() + 1);
            match frame["type"].as_str().unwrap() {
                "stdout" | "stderr" => {
                    let data = STANDARD.decode(frame["data"].as_str().unwrap()).unwrap();
                    assert!((1..=8192).contains(&data.len()));
                    if frame["type"] == "stdout" {
                        stdout.extend(data)
                    } else {
                        stderr.extend(data)
                    }
                }
                "exit" => statuses.push(frame["code"].as_u64().unwrap() as i32),
                _ => panic!("unexpected frame: {frame}"),
            }
        }
        assert_eq!(
            result.exit_code,
            Some(statuses.last().copied().unwrap_or(0))
        );
        match case.as_str() {
            "idle" => assert_eq!(frames.len(), 1),
            "workers" => {
                assert_eq!(statuses, [0, 0, 0, 2]);
                assert!(stdout.len() > 8192);
                assert!(stderr.starts_with(b"diff --smart:"));
            }
            "package" => {
                assert_eq!(statuses, [0, 0, 0, 1]);
                assert!(stderr.is_empty());
                assert!(
                    stdout.starts_with("src/a 中文.rs\nmarker".as_bytes()),
                    "{}",
                    String::from_utf8_lossy(&stdout)
                );
            }
            _ => panic!("unknown case {case}"),
        }
    }
}
