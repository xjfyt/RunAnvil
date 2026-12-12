use runanvil::runtime::Runtime;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::path::Path;
use std::process::Command;

fn executable(path: &Path, data: &[u8]) {
    fs::write(path, data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn partial_installation_is_scoped_to_an_explicit_layout_and_validated() {
    let root = std::env::temp_dir().join(format!("runanvil-extras-{}", std::process::id()));
    let base = root.join("components");
    let extras = root.join("extras");
    let manifest_file = extras.join("manifest.json");
    fs::create_dir(&root).unwrap();
    fs::create_dir(&base).unwrap();
    fs::create_dir(&extras).unwrap();
    let empty = json!({
        "schemaVersion": 1,
        "platform": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
    });
    fs::write(base.join("manifest.json"), empty.to_string()).unwrap();
    let program = extras.join(if cfg!(windows) { "goawk.exe" } else { "goawk" });
    let data = b"fixture for discovery";
    executable(&program, data);
    let mut partial = empty.clone();
    partial["goawk"] = json!({
        "version": "1.33.0",
        "sha256": format!("{:x}", Sha256::digest(data))
    });
    fs::write(&manifest_file, partial.to_string()).unwrap();
    let caps = Runtime::open(Some(&base), None).unwrap().capabilities();
    assert_eq!(caps["components"]["goawk"]["configured"], true);
    assert_eq!(caps["components"]["astgrep"]["configured"], false);
    let other = root.join("other");
    fs::rename(&base, &other).unwrap();
    let caps = Runtime::open(Some(&other), None).unwrap().capabilities();
    assert_eq!(caps["components"]["goawk"]["configured"], false);
    fs::rename(&other, &base).unwrap();

    for (field, value) in [
        ("schemaVersion", json!(2)),
        ("platform", json!("wrong-arch")),
        ("unknown", json!({})),
        ("goawk", json!(null)),
        ("goawk", json!({"version":"0.0.1","sha256":"0".repeat(64)})),
    ] {
        let mut invalid = partial.clone();
        invalid[field] = value;
        fs::write(&manifest_file, invalid.to_string()).unwrap();
        assert!(Runtime::open(Some(&base), None).is_err());
    }
    fs::write(&manifest_file, partial.to_string()).unwrap();
    fs::write(&program, b"changed").unwrap();
    assert!(Runtime::open(Some(&base), None).is_err());
    let output = Command::new(env!("CARGO_BIN_EXE_runanvil"))
        .arg("--components")
        .arg(&base)
        .args(["exec", "--", "goawk", "-version"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(125));
    assert!(String::from_utf8_lossy(&output.stderr).contains("SHA-256"));

    fs::remove_file(program).unwrap();
    fs::remove_file(manifest_file).unwrap();
    fs::remove_file(base.join("manifest.json")).unwrap();
    fs::remove_dir(extras).unwrap();
    fs::remove_dir(base).unwrap();
    fs::remove_dir(root).unwrap();
}
