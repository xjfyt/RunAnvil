use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const MANIFEST_LIMIT: u64 = 16 * 1024;
const COMPONENT_LIMIT: u64 = 128 * 1024 * 1024;
const COREUTILS_VERSION: &str = "2026.9.3";
const FASTSH_VERSION: &str = "1.4.3";
fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentId {
    Coreutils,
    Fastsh,
    Ripgrep,
    Fd,
    Jq,
    Goawk,
    Astgrep,
    Fdfind,
    Jqfull,
    Omnidiff,
}

impl ComponentId {
    pub(crate) const EXTRAS: &'static [Self] = if cfg!(windows) {
        &[Self::Goawk, Self::Astgrep, Self::Fdfind, Self::Jqfull]
    } else {
        &[Self::Goawk, Self::Astgrep]
    };

    pub fn name(self) -> &'static str {
        match self {
            Self::Coreutils => "coreutils",
            Self::Fastsh => "fastsh",
            Self::Ripgrep => "ripgrep",
            Self::Fd => "fd",
            Self::Jq => "jq",
            Self::Goawk => "goawk",
            Self::Astgrep => "astgrep",
            Self::Fdfind => "fdfind",
            Self::Jqfull => "jqfull",
            Self::Omnidiff => "omnidiff",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::Coreutils => COREUTILS_VERSION,
            Self::Fastsh => FASTSH_VERSION,
            Self::Ripgrep => "16.0.0",
            Self::Fd | Self::Fdfind => "10.5.2",
            Self::Jq | Self::Jqfull => "1.8.2",
            Self::Goawk => "1.33.0",
            Self::Omnidiff => "0.7.0",
            Self::Astgrep => "0.51.3",
        }
    }

    fn filename(self) -> &'static str {
        match self {
            Self::Coreutils => "coreutils.exe",
            Self::Fastsh => "fastsh.exe",
            Self::Ripgrep => {
                if cfg!(windows) {
                    "rg.exe"
                } else {
                    "rg"
                }
            }
            Self::Goawk if cfg!(windows) => "goawk.exe",
            Self::Astgrep if cfg!(windows) => "astgrep.exe",
            Self::Fdfind => "fdfind.exe",
            Self::Omnidiff if cfg!(windows) => "omnidiff.exe",
            Self::Jqfull => "jqfull.exe",
            _ => self.name(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    platform: String,
    coreutils: Option<ManifestEntry>,
    fastsh: Option<ManifestEntry>,
    ripgrep: Option<ManifestEntry>,
    fd: Option<ManifestEntry>,
    jq: Option<ManifestEntry>,
    #[serde(default)]
    coreutils_aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ExtrasManifest {
    schema_version: u32,
    platform: String,
    goawk: Option<ManifestEntry>,
    astgrep: Option<ManifestEntry>,
    fdfind: Option<ManifestEntry>,
    jqfull: Option<ManifestEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    version: String,
    sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ComponentScope {
    All,
    Script,
    Workspace,
    Native,
    Only(ComponentId),
}

pub(crate) struct Components {
    bin: Option<PathBuf>,
    files: BTreeMap<ComponentId, PathBuf>,
    aliases: BTreeSet<String>,
}

impl Components {
    pub(crate) fn load(directory: Option<&Path>) -> io::Result<Self> {
        Self::load_with_scope(directory, ComponentScope::All)
    }

    /// Scripts use only the base package. No optional binary is bound into a
    /// shell function or included in the child search path.
    pub(crate) fn load_for_script(directory: Option<&Path>) -> io::Result<Self> {
        Self::load_with_scope(directory, ComponentScope::Script)
    }

    pub(crate) fn load_with_scope(
        directory: Option<&Path>,
        scope: ComponentScope,
    ) -> io::Result<Self> {
        let mut result = Self {
            bin: None,
            files: BTreeMap::new(),
            aliases: BTreeSet::new(),
        };
        if scope == ComponentScope::Native {
            return Ok(result);
        }
        #[cfg(runanvil_single)]
        if directory.is_none() {
            let program = std::env::current_exe()?;
            #[cfg(windows)]
            let ids = [ComponentId::Ripgrep, ComponentId::Fastsh];
            #[cfg(unix)]
            let ids = [ComponentId::Ripgrep, ComponentId::Fd, ComponentId::Jq];
            for id in ids {
                if !matches!(scope, ComponentScope::Only(selected) if selected != id) {
                    result.files.insert(id, program.clone());
                }
            }
            return Ok(result);
        }
        let Some(directory) = directory else {
            return Ok(result);
        };
        let directory = directory.canonicalize()?;
        let manifest: Manifest = read_manifest(&directory)?;
        if manifest.schema_version != 1 || manifest.platform != platform() {
            return Err(invalid("组件清单版本或平台不受支持"));
        }

        if (cfg!(unix)
            && (manifest.coreutils.is_some()
                || manifest.fastsh.is_some()
                || !manifest.coreutils_aliases.is_empty()))
            || (cfg!(windows) && (manifest.fd.is_some() || manifest.jq.is_some()))
        {
            return Err(invalid("清单包含不适用于当前系统的组件"));
        }
        let base_package = matches!(scope, ComponentScope::All | ComponentScope::Script);
        for (id, entry) in [
            (ComponentId::Coreutils, manifest.coreutils),
            (ComponentId::Fastsh, manifest.fastsh),
            (ComponentId::Ripgrep, manifest.ripgrep),
            (ComponentId::Fd, manifest.fd),
            (ComponentId::Jq, manifest.jq),
        ] {
            let workspace = scope == ComponentScope::Workspace
                && matches!(id, ComponentId::Ripgrep | ComponentId::Fastsh);
            if (base_package || workspace || scope == ComponentScope::Only(id))
                && let Some(path) = validate_component(&directory, id, entry)?
            {
                result.files.insert(id, path);
            }
        }
        if base_package || scope == ComponentScope::Only(ComponentId::Coreutils) {
            let bin = directory.join("bin");
            result.aliases = validate_aliases(
                &bin,
                result.executable(ComponentId::Coreutils),
                manifest.coreutils_aliases,
            )?;
            if !result.aliases.is_empty() {
                result.bin = Some(bin);
            }
        }
        if directory
            .file_name()
            .is_some_and(|name| name == "components")
            && let Some(root) = directory.parent()
        {
            if scope == ComponentScope::All
                || matches!(scope, ComponentScope::Only(id) if ComponentId::EXTRAS.contains(&id))
            {
                result.load_extras(root, scope)?;
            }
            if scope == ComponentScope::All || scope == ComponentScope::Only(ComponentId::Omnidiff)
            {
                result.load_omnidiff(root)?;
            }
        }
        Ok(result)
    }

    fn optional_directory(root: &Path, name: &str) -> io::Result<Option<PathBuf>> {
        let directory = root.join(name);
        let metadata = match directory.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        if !metadata.file_type().is_dir() || directory.canonicalize()? != directory {
            return Err(invalid(format!("{name} 必须是安装目录的实际子目录")));
        }
        Ok(Some(directory))
    }

    // A separate upstream install, never resolved from PATH or a caller-provided manifest.
    fn load_omnidiff(&mut self, root: &Path) -> io::Result<()> {
        let Some(directory) = Self::optional_directory(root, "providers")? else {
            return Ok(());
        };
        let id = ComponentId::Omnidiff;
        match directory.join(id.filename()).symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let lock: Value = serde_json::from_str(include_str!("../integrations/omnidiff/lock.json"))
            .map_err(io::Error::other)?;
        let sha256 = lock["platforms"][platform()]["binarySha256"]
            .as_str()
            .ok_or_else(|| invalid("当前平台没有受支持的 OmniDiff 程序"))?;
        if lock["schemaVersion"] != 1 || lock["version"] != id.version() {
            return Err(invalid("OmniDiff 版本与内置清单不符"));
        }
        let entry = ManifestEntry {
            version: id.version().to_owned(),
            sha256: sha256.to_owned(),
        };
        if let Some(path) = validate_component(&directory, id, Some(entry))? {
            self.files.insert(id, path);
        }
        Ok(())
    }

    fn load_extras(&mut self, root: &Path, scope: ComponentScope) -> io::Result<()> {
        let Some(directory) = Self::optional_directory(root, "extras")? else {
            return Ok(());
        };
        let manifest: ExtrasManifest = read_manifest(&directory)?;
        if manifest.schema_version != 1 || manifest.platform != platform() {
            return Err(invalid("扩展清单版本或平台不受支持"));
        }
        let entries = [
            (ComponentId::Goawk, manifest.goawk),
            (ComponentId::Astgrep, manifest.astgrep),
            (ComponentId::Fdfind, manifest.fdfind),
            (ComponentId::Jqfull, manifest.jqfull),
        ];
        if entries.iter().all(|(_, entry)| entry.is_none()) {
            return Err(invalid("扩展清单为空"));
        }
        for (id, entry) in entries {
            if entry.is_some() && !ComponentId::EXTRAS.contains(&id) {
                return Err(invalid("扩展清单包含不适用于当前系统的组件"));
            }
            if (scope == ComponentScope::All || scope == ComponentScope::Only(id))
                && let Some(path) = validate_component(&directory, id, entry)?
            {
                self.files.insert(id, path);
            }
        }
        Ok(())
    }

    pub(crate) fn executable(&self, id: ComponentId) -> Option<&Path> {
        self.files.get(&id).map(PathBuf::as_path)
    }

    pub(crate) fn bin(&self) -> Option<PathBuf> {
        self.bin.clone()
    }

    pub(crate) fn capabilities(&self) -> Value {
        let mut value = json!({});
        for id in [
            ComponentId::Coreutils,
            ComponentId::Fastsh,
            ComponentId::Ripgrep,
            ComponentId::Fd,
            ComponentId::Jq,
            ComponentId::Omnidiff,
        ]
        .into_iter()
        .chain(ComponentId::EXTRAS.iter().copied())
        {
            value[id.name()] =
                json!({"configured": self.files.contains_key(&id), "testedVersion": id.version()});
        }
        value["coreutils"]["shellAliases"] = json!(self.aliases);
        value
    }
}

fn read_manifest<T: serde::de::DeserializeOwned>(directory: &Path) -> io::Result<T> {
    let path = directory.join("manifest.json");
    if !path.symlink_metadata()?.file_type().is_file() {
        return Err(invalid("组件清单必须是普通文件"));
    }
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Err(invalid("组件清单超过 16 KiB"));
    }
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

fn validate_component(
    directory: &Path,
    id: ComponentId,
    entry: Option<ManifestEntry>,
) -> io::Result<Option<PathBuf>> {
    let Some(entry) = entry else {
        return Ok(None);
    };
    if entry.version != id.version()
        || entry.sha256.len() != 64
        || !entry.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        return Err(invalid(format!("{} 的组件版本或 SHA-256 无效", id.name())));
    }
    let path = directory.join(id.filename());
    if !path.symlink_metadata()?.file_type().is_file() {
        return Err(invalid(format!("{} 必须是普通文件", id.filename())));
    }
    let path = path.canonicalize()?;
    if path.parent() != Some(directory) {
        return Err(invalid(format!("{} 解析到了组件目录之外", id.filename())));
    }
    let file = File::open(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if file.metadata()?.permissions().mode() & 0o111 == 0 {
            return Err(invalid(format!("{} 缺少执行权限", id.filename())));
        }
    }
    let mut file = file.take(COMPONENT_LIMIT + 1);
    let mut digest = Sha256::new();
    let size = io::copy(&mut file, &mut digest)?;
    if size == 0 || size > COMPONENT_LIMIT {
        return Err(invalid(format!("{} 的文件大小无效", id.filename())));
    }
    if !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(&entry.sha256) {
        return Err(invalid(format!(
            "{} 的 SHA-256 与清单不一致",
            id.filename()
        )));
    }
    Ok(Some(path))
}

fn validate_aliases(
    bin: &Path,
    coreutils: Option<&Path>,
    declared: Vec<String>,
) -> io::Result<BTreeSet<String>> {
    let mut aliases = BTreeSet::new();
    for alias in declared {
        if !crate::backend::COREUTILS_COMMANDS.contains(&alias.as_str()) || !aliases.insert(alias) {
            return Err(invalid("组件清单含无效或重复的命令别名"));
        }
    }

    if aliases.is_empty() && !bin.exists() {
        return Ok(aliases);
    }
    if !bin.symlink_metadata()?.file_type().is_dir() || bin.canonicalize()?.parent() != bin.parent()
    {
        return Err(invalid("组件 bin 必须是实际的子目录"));
    }
    let mut seen = BTreeSet::new();
    for item in fs::read_dir(bin)? {
        let item = item?;
        let filename = item.file_name();
        let Some(alias) = filename.to_str().and_then(|name| name.strip_suffix(".exe")) else {
            return Err(invalid("组件 bin 含未声明的文件"));
        };
        if !aliases.contains(alias) || !item.file_type()?.is_file() {
            return Err(invalid("组件 bin 含未声明的文件"));
        }
        let executable = coreutils.ok_or_else(|| invalid("别名需要 Coreutils 组件"))?;
        if !same_file::is_same_file(item.path(), executable)? {
            return Err(invalid(format!("{alias}.exe 必须链接到已验证的 Coreutils")));
        }
        seen.insert(alias.to_owned());
    }
    if seen != aliases {
        return Err(invalid("组件 bin 缺失声明的命令别名"));
    }
    Ok(aliases)
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    static NEXT_FIXTURE: AtomicUsize = AtomicUsize::new(0);

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let name = format!(
                "runanvil-component-{}-{}",
                std::process::id(),
                NEXT_FIXTURE.fetch_add(1, Ordering::Relaxed)
            );
            let path = std::env::temp_dir().join(name);
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn configure(&self) {
            let coreutils = b"coreutils fixture";
            let fastsh = b"fastsh fixture";
            fs::write(self.0.join("coreutils.exe"), coreutils).unwrap();
            fs::write(self.0.join("fastsh.exe"), fastsh).unwrap();
            let manifest = json!({
                "schemaVersion": 1,
                "platform": platform(),
                "coreutils": { "version": COREUTILS_VERSION, "sha256": format!("{:x}", Sha256::digest(coreutils)) },
                "fastsh": { "version": FASTSH_VERSION, "sha256": format!("{:x}", Sha256::digest(fastsh)) },
                "coreutilsAliases": [],
            });
            fs::write(self.0.join("manifest.json"), manifest.to_string()).unwrap();
        }

        fn open(&self, scope: ComponentScope) -> io::Result<Components> {
            Components::load_with_scope(Some(&self.0), scope)
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            for name in ["manifest.json", "coreutils.exe", "fastsh.exe"] {
                let _ = fs::remove_file(self.0.join(name));
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn native_commands_do_not_read_the_bundle() {
        let fixture = Fixture::new();
        assert!(fixture.open(ComponentScope::Native).is_ok());
        assert!(fixture.open(ComponentScope::All).is_err());
    }

    #[test]
    fn coreutils_ignores_unselected_fastsh_but_discovery_still_checks_it() {
        let fixture = Fixture::new();
        fixture.configure();
        fs::write(fixture.0.join("fastsh.exe"), b"unexpected component").unwrap();
        let components = fixture
            .open(ComponentScope::Only(ComponentId::Coreutils))
            .unwrap();

        assert!(components.executable(ComponentId::Coreutils).is_some());
        assert!(components.executable(ComponentId::Fastsh).is_none());
        assert!(fixture.open(ComponentScope::All).is_err());
    }

    #[test]
    fn fastsh_without_a_worker_preserves_the_plain_slice_example() {
        let fixture = Fixture::new();
        fixture.configure();
        let runtime = crate::runtime::Runtime::open(Some(&fixture.0), None).unwrap();
        assert_eq!(
            runtime.compact_capabilities()["registry"]["batchSlice"],
            false
        );
        let view = runtime.agent_capabilities();
        assert_eq!(
            view["examples"],
            json!([
                {"argv":["slice", "src/main.rs:1-30"]},
                {"argv":["compact", "build.log"]}
            ])
        );
    }

    #[test]
    fn workspace_checks_only_its_two_external_backends() {
        let fixture = Fixture::new();
        fixture.configure();
        fs::write(fixture.0.join("coreutils.exe"), b"unexpected component").unwrap();
        let components = fixture.open(ComponentScope::Workspace).unwrap();
        assert!(components.executable(ComponentId::Fastsh).is_some());
        assert!(components.executable(ComponentId::Coreutils).is_none());
        assert!(components.bin().is_none());
        fs::write(fixture.0.join("fastsh.exe"), b"unexpected component").unwrap();
        assert!(fixture.open(ComponentScope::Workspace).is_err());
    }

    #[test]
    fn hosted_fastsh_excludes_coreutils_and_alias_path() {
        let fixture = Fixture::new();
        fixture.configure();
        fs::write(fixture.0.join("coreutils.exe"), b"unexpected component").unwrap();
        let components = fixture
            .open(ComponentScope::Only(ComponentId::Fastsh))
            .unwrap();

        assert!(components.executable(ComponentId::Fastsh).is_some());
        assert!(components.executable(ComponentId::Coreutils).is_none());
        assert!(components.bin().is_none());
        assert!(fixture.open(ComponentScope::All).is_err());
        fs::write(fixture.0.join("fastsh.exe"), b"unexpected component").unwrap();
        assert!(
            fixture
                .open(ComponentScope::Only(ComponentId::Fastsh))
                .is_err()
        );
    }
}
