use std::collections::BTreeSet;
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
const WINDOWS_X64: &str = "windows-x86_64";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentId {
    Coreutils,
    Fastsh,
}

impl ComponentId {
    pub fn name(self) -> &'static str {
        match self {
            Self::Coreutils => "coreutils",
            Self::Fastsh => "fastsh",
        }
    }

    fn version(self) -> &'static str {
        match self {
            Self::Coreutils => COREUTILS_VERSION,
            Self::Fastsh => FASTSH_VERSION,
        }
    }

    fn filename(self) -> &'static str {
        match self {
            Self::Coreutils => "coreutils.exe",
            Self::Fastsh => "fastsh.exe",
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
    #[serde(default)]
    coreutils_aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestEntry {
    version: String,
    sha256: String,
}

pub(crate) struct Components {
    directory: Option<PathBuf>,
    coreutils: Option<PathBuf>,
    fastsh: Option<PathBuf>,
    aliases: BTreeSet<String>,
}

impl Components {
    pub(crate) fn load(directory: Option<&Path>) -> io::Result<Self> {
        let mut result = Self {
            directory: None,
            coreutils: None,
            fastsh: None,
            aliases: BTreeSet::new(),
        };
        let Some(directory) = directory else {
            return Ok(result);
        };
        if !cfg!(all(windows, target_arch = "x86_64")) {
            return Err(invalid("此构建只支持 Windows x64 的随包组件"));
        }
        let directory = directory.canonicalize()?;
        let manifest_path = directory.join("manifest.json");
        let file = File::open(&manifest_path)?;
        let mut bytes = Vec::new();
        file.take(MANIFEST_LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MANIFEST_LIMIT {
            return Err(invalid("组件清单超过 16 KiB"));
        }
        let manifest: Manifest = serde_json::from_slice(&bytes).map_err(io::Error::other)?;
        if manifest.schema_version != 1 || manifest.platform != WINDOWS_X64 {
            return Err(invalid("组件清单版本或平台不受支持"));
        }

        result.coreutils =
            validate_component(&directory, ComponentId::Coreutils, manifest.coreutils)?;
        result.fastsh = validate_component(&directory, ComponentId::Fastsh, manifest.fastsh)?;
        result.aliases = validate_aliases(
            &directory.join("bin"),
            result.coreutils.as_deref(),
            manifest.coreutils_aliases,
        )?;
        result.directory = Some(directory);
        Ok(result)
    }

    pub(crate) fn executable(&self, id: ComponentId) -> Option<&Path> {
        match id {
            ComponentId::Coreutils => self.coreutils.as_deref(),
            ComponentId::Fastsh => self.fastsh.as_deref(),
        }
    }

    pub(crate) fn bin(&self) -> Option<PathBuf> {
        self.directory
            .as_ref()
            .map(|directory| directory.join("bin"))
    }

    pub(crate) fn capabilities(&self) -> Value {
        json!({
            "coreutils": {
                "configured": self.coreutils.is_some(),
                "testedVersion": COREUTILS_VERSION,
                "shellAliases": self.aliases,
            },
            "fastsh": {
                "configured": self.fastsh.is_some(),
                "testedVersion": FASTSH_VERSION,
            },
        })
    }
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
    let mut file = File::open(&path)?.take(COMPONENT_LIMIT + 1);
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
