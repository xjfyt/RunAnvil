use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{self, Invocation, NativeCommand, Plan};
use crate::component::{ComponentId, ComponentScope, Components};
use crate::process::{self, ProcessOutput, ProcessSpec, Termination};

const MAX_ARGUMENTS: usize = 512;
const MAX_COMMAND_BYTES: usize = 16 * 1024;
pub(crate) const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const DEFAULT_OUTPUT_BYTES: usize = 64 * 1024;
pub(crate) const MAX_TIMEOUT_MS: u64 = 300_000;
const DEFAULT_TIMEOUT_MS: u64 = 60_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct RunRequest {
    pub argv: Option<Vec<String>>,
    pub script: Option<String>,
    pub cwd: Option<PathBuf>,
    pub timeout_ms: Option<u64>,
    pub max_output_bytes: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub stdout_base64: String,
    pub stderr_base64: String,
    pub stdout_text: Option<String>,
    pub stderr_text: Option<String>,
    pub exit_code: Option<i32>,
    pub exit_code_scope: &'static str,
    pub termination: &'static str,
    pub backend: &'static str,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub capture_complete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<Fallback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_meaning: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files_has_more: Option<bool>,
}

/// A route chosen before starting any process, never a replay.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Fallback {
    pub requested: &'static str,
    pub selected: &'static str,
    pub reason: &'static str,
}

#[derive(Debug)]
pub struct RuntimeError {
    pub code: &'static str,
    pub message: String,
}

impl RuntimeError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// Classify failures using the stage that generated the error, not process output.
    pub fn details(&self) -> Value {
        let (phase, state, hint) = match self.code {
            "execution_failed" => (
                "execution",
                "unknown",
                "Inspect effects before retrying. Execution may have started.",
            ),
            "component_invalid" => (
                "verification",
                "notStarted",
                "Verify the installed package and its checksums.",
            ),
            "component_unavailable" | "unknown_command" => (
                "selection",
                "notStarted",
                "Check capabilities and the selected component.",
            ),
            "invalid_cwd" | "cwd_outside_root" => (
                "cwd",
                "notStarted",
                "Choose an existing working directory inside the configured root.",
            ),
            "scripts_disabled" | "host_supervision_required" => (
                "authorization",
                "notStarted",
                "Check the session permissions.",
            ),
            "invalid_command"
            | "invalid_invocation"
            | "unsupported_stdin"
            | "invalid_budget"
            | "unsupported_platform" => (
                "validation",
                "notStarted",
                "Check the command arguments and limits.",
            ),
            _ => (
                "unknown",
                "unknown",
                "Inspect the original failure before retrying.",
            ),
        };
        json!({"code":self.code,"phase":phase,"executionState":state,"hint":hint})
    }
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for RuntimeError {}

pub struct Runtime {
    components: Components,
    root: Option<PathBuf>,
    default_cwd: PathBuf,
    worker: Option<PathBuf>,
    allow_fallback: bool,
    #[cfg(unix)]
    allow_posix_scripts: bool,
}

impl Runtime {
    pub fn open(components: Option<&Path>, root: Option<&Path>) -> Result<Self, RuntimeError> {
        Self::open_inner(root, || Components::load(components))
    }

    pub(crate) fn open_workspace(
        components: Option<&Path>,
        root: Option<&Path>,
    ) -> Result<Self, RuntimeError> {
        check_host(root)?;
        Self::open_inner(root, || {
            Components::load_with_scope(components, ComponentScope::Workspace)
        })
    }

    /// Verify the base package for a single script. Unix callers must still
    /// opt in to shell execution with with_posix_scripts().
    pub fn open_for_script(
        components: Option<&Path>,
        root: Option<&Path>,
    ) -> Result<Self, RuntimeError> {
        Self::open_inner(root, || Components::load_for_script(components))
    }

    pub fn open_for_plan(
        components: Option<&Path>,
        root: Option<&Path>,
        plan: &Plan,
        host_supervised: bool,
    ) -> Result<Self, RuntimeError> {
        if host_supervised {
            check_host(root)?;
        }
        let scope = match plan {
            Plan::Native { .. } | Plan::System { .. } | Plan::Worker { .. } => {
                ComponentScope::Native
            }
            Plan::LimitedFiles { .. } => ComponentScope::Only(ComponentId::Ripgrep),
            Plan::External { component, .. } => ComponentScope::Only(*component),
            #[cfg(unix)]
            Plan::PosixShell(_) => return Self::open_for_script(components, root),
        };
        Self::open_inner(root, || Components::load_with_scope(components, scope))
    }

    pub fn plan_args(argv: Vec<String>) -> Result<Plan, RuntimeError> {
        let invocation = parse_invocation(Some(argv), None)?;
        backend::plan(invocation).map_err(|error| RuntimeError::new(error.code, error.message))
    }

    fn open_inner(
        root: Option<&Path>,
        load: impl FnOnce() -> io::Result<Components>,
    ) -> Result<Self, RuntimeError> {
        let root = root.map(canonical_directory).transpose()?;
        let default_cwd = match &root {
            Some(root) => root.clone(),
            None => {
                let cwd = std::env::current_dir()
                    .map_err(|error| RuntimeError::new("invalid_cwd", error.to_string()))?;
                canonical_directory(&cwd)?
            }
        };
        let components =
            load().map_err(|error| RuntimeError::new("component_invalid", error.to_string()))?;
        Ok(Self {
            components,
            root,
            default_cwd,
            worker: None,
            allow_fallback: false,
            #[cfg(unix)]
            allow_posix_scripts: false,
        })
    }

    /// Explicitly supply the trusted RunAnvil CLI. Never launch an embedding host as a worker.
    pub fn with_worker(mut self, executable: &Path) -> Result<Self, RuntimeError> {
        if !executable.is_absolute() || !executable.is_file() {
            return Err(RuntimeError::new(
                "component_invalid",
                "expected an absolute RunAnvil worker path",
            ));
        }
        self.worker = Some(executable.to_owned());
        Ok(self)
    }

    /// Opt in to the documented pre-execution alternatives only.
    pub fn with_fallback(mut self) -> Self {
        self.allow_fallback = true;
        self
    }

    pub(crate) fn fallback_enabled(&self) -> bool {
        self.allow_fallback
    }

    /// Single-command CLI verifies only the selected alternative, if needed.
    pub fn with_cli_fallback(
        mut self,
        directory: Option<&Path>,
        plan: &Plan,
    ) -> Result<Self, RuntimeError> {
        if cfg!(windows)
            && let Plan::External {
                component: ComponentId::Omnidiff,
                args,
            } = plan
            && args.first().is_some_and(|arg| arg == "--context")
            && self.components.executable(ComponentId::Omnidiff).is_none()
        {
            self.components =
                Components::load_with_scope(directory, ComponentScope::Only(ComponentId::Fastsh))
                    .map_err(|error| RuntimeError::new("component_invalid", error.to_string()))?;
        }
        Ok(self.with_fallback())
    }

    fn worker_args(
        &self,
        command: &str,
        mut args: Vec<std::ffi::OsString>,
    ) -> Result<(PathBuf, Vec<std::ffi::OsString>), RuntimeError> {
        let program = self.worker.clone().ok_or_else(|| {
            RuntimeError::new("component_unavailable", "No RunAnvil worker configured")
        })?;
        args.splice(0..0, ["__worker".into(), command.into()]);
        Ok((program, args))
    }

    /// Permit trusted callers to use the system /bin/sh. The working directory
    /// restriction does not constrain what a shell script may access.
    #[cfg(unix)]
    pub fn with_posix_scripts(mut self) -> Self {
        self.allow_posix_scripts = true;
        self
    }

    pub fn scripts_enabled(&self) -> bool {
        #[cfg(unix)]
        return self.allow_posix_scripts && backend::posix_shell().is_some();
        #[cfg(not(unix))]
        self.components.executable(ComponentId::Fastsh).is_some()
    }

    pub(crate) fn has_worker(&self) -> bool {
        self.worker.is_some()
    }

    /// Check only the route selected for a literal example. No fallback or execution.
    pub(crate) fn plan_available(&self, plan: &Plan) -> bool {
        match plan {
            Plan::Worker { .. } => self.has_worker(),
            Plan::LimitedFiles { .. } => self.components.executable(ComponentId::Ripgrep).is_some(),
            Plan::External { component, .. } => self.components.executable(*component).is_some(),
            Plan::System { name, .. } => backend::system_program(name).is_some(),
            Plan::Native { .. } => true,
            #[cfg(unix)]
            Plan::PosixShell(_) => self.scripts_enabled(),
        }
    }

    pub fn capabilities(&self) -> Value {
        let components = self.components.capabilities();
        let mut registry = backend::capabilities();
        // Worker modes are independent of the ordinary commands' providers.
        registry["lsNames"] = json!(cfg!(windows) && self.has_worker());
        registry["fileReaders"] =
            json!(cfg!(windows) && self.components.executable(ComponentId::Fastsh).is_some());
        registry["symbolOutline"] = json!(self.has_worker());
        registry["batchSlice"] = json!(self.has_worker());
        registry["smartDiff"] = json!(self.has_worker());
        if let Some(commands) = registry["commands"].as_array_mut() {
            for command in commands {
                if let Some(id) = command["backend"].as_str()
                    && id != "system"
                {
                    command["available"] = if id == "builtin" {
                        json!(self.has_worker())
                    } else {
                        components[id]["configured"].clone()
                    };
                }
            }
        }
        let report = json!({
            "schemaVersion": 1,
            "version": env!("CARGO_PKG_VERSION"),
            "platform": { "os": std::env::consts::OS, "arch": std::env::consts::ARCH },
            "registry": registry,
            "components": components,
            "rootConfigured": self.root.is_some(),
            "osSandbox": false,
            "fallbackEnabled": self.allow_fallback,
            "hostSupervisedExec": process::HOST_SUPERVISED_SUPPORTED,
            "limits": {
                "maxArguments": MAX_ARGUMENTS,
                "maxCommandBytes": MAX_COMMAND_BYTES,
                "defaultOutputBytesPerStream": DEFAULT_OUTPUT_BYTES,
                "maxOutputBytesPerStream": MAX_OUTPUT_BYTES,
                "defaultTimeoutMs": DEFAULT_TIMEOUT_MS,
                "maxTimeoutMs": MAX_TIMEOUT_MS,
            },
        });
        #[cfg(runanvil_single)]
        let report = {
            let mut report = report;
            report["runtimeLayout"] = json!("single-executable-v1");
            report
        };
        report
    }

    /// Group available commands without repeating each provider and origin.
    pub fn compact_capabilities(&self) -> Value {
        let mut caps = self.capabilities();
        let registry = &mut caps["registry"];
        let mut groups = std::collections::BTreeMap::<String, Vec<String>>::new();
        let mut native = json!({});
        if let Value::Array(commands) = registry["commands"].take() {
            for command in commands {
                let (Some(name), Some(backend)) =
                    (command["name"].as_str(), command["backend"].as_str())
                else {
                    continue;
                };
                if command["available"] == true {
                    groups
                        .entry(backend.to_owned())
                        .or_default()
                        .push(name.to_owned());
                }
                if command["nativeFastPath"].is_string() {
                    native[name] = command["nativeFastPath"].clone();
                }
            }
        }
        *registry = json!({
            "commandsByBackend":groups,
            "lsNames":registry["lsNames"].take(),
            "fileReaders":registry["fileReaders"].take(),
            "symbolOutline":registry["symbolOutline"].take(),
            "batchSlice":registry["batchSlice"].take(),
            "smartDiff":registry["smartDiff"].take(),
            "nativeFastPaths":native,
            "dialects":registry["dialects"].take(),
            "aliases":registry["aliases"].take()
        });
        caps
    }

    pub fn execute(
        &self,
        request: RunRequest,
        cancel: &AtomicBool,
    ) -> Result<RunResult, RuntimeError> {
        self.execute_inner(request, cancel, false, false)
    }

    pub(crate) fn execute_compact(
        &self,
        request: RunRequest,
        cancel: &AtomicBool,
    ) -> Result<RunResult, RuntimeError> {
        self.execute_inner(request, cancel, false, true)
    }

    /// Forward local CLI input to a direct external command.
    pub fn execute_with_stdin(
        &self,
        request: RunRequest,
        cancel: &AtomicBool,
    ) -> Result<RunResult, RuntimeError> {
        self.execute_inner(request, cancel, true, false)
    }

    /// Stream command output into a Windows host's inherited pipes. The host Job
    /// owns the entire tree, wait budget and cancellation.
    pub fn execute_host_supervised(
        &self,
        argv: Vec<String>,
        requested_cwd: Option<&Path>,
    ) -> Result<u32, RuntimeError> {
        self.execute_host(argv, requested_cwd, None)
    }

    pub(crate) fn execute_host(
        &self,
        argv: Vec<String>,
        requested_cwd: Option<&Path>,
        stream: Option<&mut process::StreamSink<'_>>,
    ) -> Result<u32, RuntimeError> {
        check_host(self.root.as_deref())?;
        let cwd = self.resolve_cwd(requested_cwd)?;
        // Only a supervising host opts in. Ordinary CLI, legacy workers
        // and multi-file compact keep their previous byte contract.
        let plan = match argv.as_slice() {
            [cmd, file]
                if cmd == "compact"
                    && !file.starts_with('-')
                    && self.has_worker()
                    && std::env::var("RUNANVIL_HOST_COMPACT_LINES").as_deref() == Ok("1") =>
            {
                Plan::Worker {
                    command: "compact-lines",
                    args: vec![file.into()],
                }
            }
            _ => Self::plan_args(argv)?,
        };
        // A future route change must never bypass framing or add a backend to this profile.
        if stream.is_some()
            && !matches!(
                &plan,
                Plan::LimitedFiles { .. }
                    | Plan::Worker {
                        command: "outline" | "slice-batch" | "smart-diff" | "compact-lines",
                        ..
                    }
                    | Plan::External {
                        component: ComponentId::Ripgrep | ComponentId::Fastsh,
                        ..
                    }
            )
        {
            return Err(RuntimeError::new(
                "invalid_command",
                "unsupported workspace backend",
            ));
        }
        let result = match plan {
            Plan::LimitedFiles { args, count, null } => process::execute_host_supervised(
                self.executable(ComponentId::Ripgrep)?,
                &component_args(ComponentId::Ripgrep, args, true),
                &cwd,
                None,
                None,
                Some((count, null)),
                stream,
            ),
            Plan::Worker { command, args } => {
                let (program, args) = self.worker_args(command, args)?;
                process::execute_host_supervised(&program, &args, &cwd, None, None, None, stream)
            }
            Plan::Native { command, args } => {
                let output =
                    native_execute(command, &args, MAX_COMMAND_BYTES, &AtomicBool::new(false));
                let mut stdout = io::stdout().lock();
                stdout
                    .write_all(&output.stdout)
                    .and_then(|()| stdout.flush())
                    .map(|()| output.exit_code.unwrap_or(125) as u32)
            }
            #[cfg(unix)]
            Plan::PosixShell(_) => unreachable!("argv cannot select a shell"),
            Plan::System { .. } => {
                return Err(RuntimeError::new(
                    "unsupported_platform",
                    "System commands cannot use Windows host supervision",
                ));
            }
            Plan::External { component, args } => {
                let program = self.executable(component)?;
                let bundle_dir = (component == ComponentId::Coreutils)
                    .then(|| self.components.bin())
                    .flatten();
                let fastsh_root = if component == ComponentId::Fastsh {
                    self.root.as_deref()
                } else {
                    None
                };
                process::execute_host_supervised(
                    program,
                    &component_args(component, args, true),
                    &cwd,
                    bundle_dir.as_deref(),
                    fastsh_root,
                    None,
                    stream,
                )
            }
        };
        result.map_err(|error| RuntimeError::new("execution_failed", error.to_string()))
    }

    fn execute_inner(
        &self,
        request: RunRequest,
        cancel: &AtomicBool,
        inherit_stdin: bool,
        compact: bool,
    ) -> Result<RunResult, RuntimeError> {
        let invocation = parse_invocation(request.argv, request.script)?;
        let cwd = self.resolve_cwd(request.cwd.as_deref())?;
        let timeout_ms = request.timeout_ms.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&timeout_ms) {
            return Err(RuntimeError::new(
                "invalid_budget",
                "timeoutMs 须在 1 到 300000 之间",
            ));
        }
        let output_limit = request.max_output_bytes.unwrap_or(DEFAULT_OUTPUT_BYTES);
        if output_limit > MAX_OUTPUT_BYTES {
            return Err(RuntimeError::new(
                "invalid_budget",
                "maxOutputBytes 须在 0 到 1048576 之间",
            ));
        }
        let meaning = match &invocation {
            Invocation::Argv(argv) => backend::exit_one_meaning(argv),
            Invocation::Posix(_) => None,
        };
        let fallback_argv = match &invocation {
            Invocation::Argv(argv)
                if self.allow_fallback && !inherit_stdin && backend::has_alternative(argv) =>
            {
                Some(argv.clone())
            }
            _ => None,
        };
        let mut plan = backend::plan(invocation)
            .map_err(|error| RuntimeError::new(error.code, error.message))?;
        let mut fallback = None;
        if let Plan::External { component, .. } = &plan
            && self.components.executable(*component).is_none()
            && let Some(argv) = fallback_argv
            && let Some((requested, selected, alternate)) = backend::fallback_plan(&argv)
        {
            fallback = Some(Fallback {
                requested,
                selected,
                reason: "component_unavailable",
            });
            plan = alternate;
        }
        let mut file_limit = None;
        let (program, args, backend, shell, bundle_dir) = match plan {
            Plan::LimitedFiles { args, count, null } => {
                file_limit = Some((count, null));
                let component = ComponentId::Ripgrep;
                (
                    self.executable(component)?.to_owned(),
                    component_args(component, args, false),
                    component.name(),
                    false,
                    None,
                )
            }
            Plan::Worker { command, args } => {
                if inherit_stdin {
                    return Err(RuntimeError::new(
                        "unsupported_stdin",
                        "Worker commands do not accept stdin",
                    ));
                }
                let (program, args) = self.worker_args(command, args)?;
                (program, args, "builtin", false, None)
            }
            Plan::Native { command, args } => {
                let output = native_execute(command, &args, output_limit, cancel);
                return Ok(receipt(output, "native", "process", compact));
            }
            Plan::System { name, args } => {
                let path = backend::system_program(&name).ok_or_else(|| {
                    RuntimeError::new("component_unavailable", format!("系统未提供 {name}"))
                })?;
                (path, args, "system", false, None)
            }
            #[cfg(unix)]
            Plan::PosixShell(script) => {
                if !self.allow_posix_scripts {
                    return Err(RuntimeError::new(
                        "scripts_disabled",
                        "System shell execution requires explicit authorization",
                    ));
                }
                if inherit_stdin {
                    return Err(RuntimeError::new(
                        "unsupported_stdin",
                        "Scripts do not accept --stdin",
                    ));
                }
                let path = backend::posix_shell().ok_or_else(|| {
                    RuntimeError::new("component_unavailable", "/bin/sh is not executable")
                })?;
                (path.to_owned(), self.shell_args(script), "sh", true, None)
            }
            Plan::External { component, args } => {
                let shell = component == ComponentId::Fastsh;
                if inherit_stdin && shell {
                    return Err(RuntimeError::new(
                        "unsupported_stdin",
                        "fastsh 不支持 --stdin",
                    ));
                }
                let path = self.executable(component)?.to_owned();
                let bin = matches!(component, ComponentId::Coreutils | ComponentId::Fastsh)
                    .then(|| self.components.bin())
                    .flatten();
                (
                    path,
                    component_args(component, args, false),
                    component.name(),
                    shell,
                    bin,
                )
            }
        };
        let (output, files_has_more) = process::execute_captured(
            ProcessSpec {
                program,
                args,
                cwd,
                inherit_stdin,
                bundle_dir,
                fastsh_root: (backend == "fastsh").then(|| self.root.clone()).flatten(),
                timeout: Duration::from_millis(timeout_ms),
                output_limit,
            },
            cancel,
            file_limit,
        )
        .map_err(|error| RuntimeError::new("execution_failed", error.to_string()))?;
        let mut result = receipt(
            output,
            backend,
            if shell { "shell" } else { "process" },
            compact,
        );
        result.fallback = fallback;
        result.files_has_more = files_has_more;
        if result.termination == "exited" && result.exit_code == Some(1) {
            result.exit_meaning = meaning;
        }
        Ok(result)
    }

    #[cfg(unix)]
    fn shell_args(&self, script: String) -> Vec<std::ffi::OsString> {
        // Keep the system PATH. Only verified helpers get a shell function.
        // Pass paths as data (including non-UTF-8 bytes) and consume all of
        // them before entering the script with $0=runanvil and $#=0.
        let mut paths = Vec::with_capacity(3);
        let mut source = String::new();
        for (command, id) in [
            ("rg", ComponentId::Ripgrep),
            ("fd", ComponentId::Fd),
            ("jq", ComponentId::Jq),
        ] {
            if let Some(path) = self.components.executable(id) {
                let mode = if cfg!(runanvil_single) {
                    format!(" __{command}")
                } else {
                    String::new()
                };
                source.push_str(&format!(
                    "__runanvil_{command}=$1; shift; {command}() {{ \"$__runanvil_{command}\"{mode} \"$@\"; }}\n"
                ));
                paths.push(path.as_os_str().to_owned());
            }
        }
        source.push_str(&script);
        ["-c".into(), "--".into(), source.into(), "runanvil".into()]
            .into_iter()
            .chain(paths)
            .collect()
    }

    fn executable(&self, component: ComponentId) -> Result<&Path, RuntimeError> {
        self.components.executable(component).ok_or_else(|| {
            RuntimeError::new(
                "component_unavailable",
                format!("未配置 {} 组件", component.name()),
            )
        })
    }

    fn resolve_cwd(&self, requested: Option<&Path>) -> Result<PathBuf, RuntimeError> {
        let Some(requested) = requested else {
            return Ok(self.default_cwd.clone());
        };
        let cwd = canonical_directory(&self.default_cwd.join(requested))?;
        if self
            .root
            .as_ref()
            .is_some_and(|root| !cwd.starts_with(root))
        {
            return Err(RuntimeError::new(
                "cwd_outside_root",
                "工作目录位于配置根目录之外",
            ));
        }
        Ok(cwd)
    }
}

// The selector is fixed by the registry. Keep the child boundary for supervision,
// termination, stdin and output limits, even when the code is linked into this image.
fn component_args(
    id: ComponentId,
    mut args: Vec<std::ffi::OsString>,
    host_supervised: bool,
) -> Vec<std::ffi::OsString> {
    if cfg!(runanvil_single) {
        let selector = match id {
            ComponentId::Fastsh if host_supervised => "__fastsh_host",
            ComponentId::Fastsh => "__fastsh",
            ComponentId::Ripgrep => "__rg",
            ComponentId::Fd => "__fd",
            ComponentId::Jq => "__jq",
            _ => unreachable!("not a linked component"),
        };
        args.insert(0, selector.into());
    }
    args
}

fn check_host(root: Option<&Path>) -> Result<(), RuntimeError> {
    if root.is_none() {
        return Err(RuntimeError::new(
            "host_supervision_required",
            "--host-supervised requires --root",
        ));
    }
    process::require_host_supervision()
        .map_err(|error| RuntimeError::new("host_supervision_required", error.to_string()))
}

fn canonical_directory(path: &Path) -> Result<PathBuf, RuntimeError> {
    let canonical = path
        .canonicalize()
        .map_err(|error| RuntimeError::new("invalid_cwd", error.to_string()))?;
    if !canonical.is_dir() {
        return Err(RuntimeError::new("invalid_cwd", "工作目录必须是实际目录"));
    }
    Ok(canonical)
}

fn parse_invocation(
    argv: Option<Vec<String>>,
    script: Option<String>,
) -> Result<Invocation, RuntimeError> {
    match (argv, script) {
        (Some(argv), None) if !argv.is_empty() && argv.len() <= MAX_ARGUMENTS => {
            let bytes = argv
                .iter()
                .map(|arg| arg.len().saturating_add(1))
                .sum::<usize>();
            if bytes > MAX_COMMAND_BYTES || argv.iter().any(|arg| arg.contains('\0')) {
                return Err(RuntimeError::new("invalid_command", "argv 太长或包含 NUL"));
            }
            Ok(Invocation::Argv(argv))
        }
        (None, Some(script)) if !script.trim().is_empty() => {
            if script.len() > MAX_COMMAND_BYTES || script.contains('\0') {
                return Err(RuntimeError::new(
                    "invalid_command",
                    "script 太长或包含 NUL",
                ));
            }
            Ok(Invocation::Posix(script))
        }
        _ => Err(RuntimeError::new(
            "invalid_command",
            "须传入 argv 或 script，argv 最多接受 512 项",
        )),
    }
}

fn native_execute(
    command: NativeCommand,
    args: &[String],
    output_limit: usize,
    cancel: &AtomicBool,
) -> ProcessOutput {
    let mut result = ProcessOutput {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit_code: None,
        stdout_truncated: false,
        stderr_truncated: false,
        termination: Termination::Cancelled,
        capture_complete: true,
    };
    if cancel.load(Ordering::Acquire) {
        return result;
    }
    result.termination = Termination::Exited;
    result.exit_code = Some(match command {
        NativeCommand::Echo => {
            let mut line = args.join(" ").into_bytes();
            line.push(b'\n');
            result.stdout_truncated = line.len() > output_limit;
            line.truncate(output_limit);
            result.stdout = line;
            0
        }
        NativeCommand::True => 0,
        NativeCommand::False => 1,
    });
    result
}

fn receipt(
    output: ProcessOutput,
    backend: &'static str,
    exit_code_scope: &'static str,
    compact: bool,
) -> RunResult {
    let encode = |bytes| match String::from_utf8(bytes) {
        Ok(text) if compact => (String::new(), Some(text)),
        Ok(text) => (STANDARD.encode(text.as_bytes()), Some(text)),
        Err(error) => (STANDARD.encode(error.as_bytes()), None),
    };
    let (stdout_base64, stdout_text) = encode(output.stdout);
    let (stderr_base64, stderr_text) = encode(output.stderr);
    RunResult {
        stdout_base64,
        stderr_base64,
        stdout_text,
        stderr_text,
        exit_code: output.exit_code,
        exit_code_scope,
        termination: match output.termination {
            Termination::Exited => "exited",
            Termination::TimedOut => "timedOut",
            Termination::Cancelled => "cancelled",
        },
        backend,
        stdout_truncated: output.stdout_truncated,
        stderr_truncated: output.stderr_truncated,
        capture_complete: output.capture_complete,
        fallback: None,
        exit_meaning: None,
        files_has_more: None,
    }
}
