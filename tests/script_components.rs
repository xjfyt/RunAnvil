use runanvil::runtime::Runtime;
use serde_json::json;
use std::fs;
use std::process::Command;

#[test]
fn scripts_check_the_base_package_while_discovery_and_servers_check_extras_too() {
    let root = std::env::temp_dir().join(format!("runanvil-script-scope-{}", std::process::id()));
    let base = root.join("components");
    let extras = root.join("extras");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&base).unwrap();
    fs::create_dir(&extras).unwrap();
    let manifest = json!({
        "schemaVersion": 1,
        "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    });
    fs::write(base.join("manifest.json"), manifest.to_string()).unwrap();
    fs::write(extras.join("manifest.json"), b"invalid").unwrap();
    let cli = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_runanvil"))
            .arg("--components")
            .arg(&base)
            .args(args)
            .output()
            .unwrap()
    };
    let script = Runtime::open_for_script(Some(&base), None);
    let discovery = cli(&["capabilities"]);
    let server = cli(&["serve", "stdio"]);
    #[cfg(unix)]
    let execution = cli(&["run", "--dialect", "posix", "--", "printf ready"]);

    fs::write(base.join("manifest.json"), b"invalid").unwrap();
    let invalid_script = Runtime::open_for_script(Some(&base), None);
    for dir in [&base, &extras] {
        fs::remove_file(dir.join("manifest.json")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    fs::remove_dir(root).unwrap();

    assert!(script.is_ok());
    #[cfg(unix)]
    assert_eq!(execution.stdout, b"ready");
    assert!(invalid_script.is_err());
    for output in [discovery, server] {
        assert_eq!(output.status.code(), Some(125));
        assert!(String::from_utf8_lossy(&output.stderr).contains("component_invalid"));
    }
}
