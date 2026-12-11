use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, atomic::AtomicBool};

use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Parser, Subcommand, ValueEnum};
use runanvil::protocol::{self, Protocol};
use runanvil::runtime::{RunRequest, Runtime};

#[derive(Parser)]
#[command(version, about, propagate_version = true)]
struct Cli {
    /// Trusted directory containing the component manifest and pinned helpers.
    #[arg(long, global = true)]
    components: Option<PathBuf>,
    /// Base directory for cwd, also used as the fastsh built-in file fence.
    #[arg(long, global = true)]
    root: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show registered commands and installed backends.
    Capabilities,
    /// Run a registered command with literal arguments.
    Exec {
        #[command(flatten)]
        flags: RunFlags,
        /// Forward caller stdin to the direct Coreutils process.
        #[arg(long)]
        stdin: bool,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Run a script in the installed POSIX subset backend.
    Run {
        #[command(flatten)]
        flags: RunFlags,
        #[arg(long, value_enum, default_value = "posix-subset")]
        dialect: Dialect,
        #[arg(allow_hyphen_values = true)]
        script: String,
    },
    /// Start a local stdio server for a host or MCP client.
    Serve {
        #[arg(value_enum)]
        protocol: ServeProtocol,
        /// Permit trusted local callers to execute commands under this account.
        #[arg(long)]
        allow_execution: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Dialect {
    PosixSubset,
}

#[derive(Clone, Copy, ValueEnum)]
enum ServeProtocol {
    Stdio,
    Mcp,
}

#[derive(clap::Args)]
struct RunFlags {
    #[arg(long)]
    cwd: Option<PathBuf>,
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Maximum bytes retained per stream.
    #[arg(long)]
    max_output_bytes: Option<usize>,
    /// Write a JSON result containing raw output encoded in base64.
    #[arg(long)]
    json: bool,
}

fn main() -> ExitCode {
    let Cli {
        components,
        root,
        command,
    } = Cli::parse();
    match dispatch(components, root, command) {
        Ok(exit) => ExitCode::from(exit),
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "runanvil: {error}");
            ExitCode::from(125)
        }
    }
}

fn dispatch(
    components: Option<PathBuf>,
    root: Option<PathBuf>,
    command: Command,
) -> Result<u8, Box<dyn std::error::Error>> {
    if matches!(
        &command,
        Command::Serve {
            allow_execution: true,
            ..
        }
    ) && root.is_none()
    {
        return Err("--allow-execution requires --root".into());
    }
    let default_components = std::env::current_exe()?
        .parent()
        .map(|dir| dir.join("components"))
        .filter(|dir| dir.join("manifest.json").is_file());
    let runtime = Runtime::open(
        components.as_deref().or(default_components.as_deref()),
        root.as_deref(),
    )?;
    match command {
        Command::Capabilities => {
            let mut stdout = io::stdout().lock();
            serde_json::to_writer_pretty(&mut stdout, &runtime.capabilities())?;
            writeln!(stdout)?;
            Ok(0)
        }
        Command::Exec { flags, argv, stdin } => run(&runtime, flags, Some(argv), None, stdin),
        Command::Run {
            flags,
            dialect: Dialect::PosixSubset,
            script,
        } => run(&runtime, flags, None, Some(script), false),
        Command::Serve {
            protocol,
            allow_execution,
        } => {
            let mode = match protocol {
                ServeProtocol::Stdio => Protocol::JsonRpc,
                ServeProtocol::Mcp => Protocol::Mcp,
            };
            protocol::serve(Arc::new(runtime), mode, allow_execution)?;
            Ok(0)
        }
    }
}

fn run(
    runtime: &Runtime,
    flags: RunFlags,
    argv: Option<Vec<String>>,
    script: Option<String>,
    inherit_stdin: bool,
) -> Result<u8, Box<dyn std::error::Error>> {
    let request = RunRequest {
        argv,
        script,
        cwd: flags.cwd,
        timeout_ms: flags.timeout_ms,
        max_output_bytes: flags.max_output_bytes,
    };
    let cancel = AtomicBool::new(false);
    let result = if inherit_stdin {
        runtime.execute_with_stdin(request, &cancel)?
    } else {
        runtime.execute(request, &cancel)?
    };
    let mut stdout = io::stdout().lock();
    let mut stderr = io::stderr().lock();
    if flags.json {
        serde_json::to_writer(&mut stdout, &result)?;
        writeln!(stdout)?;
    } else {
        stdout.write_all(&STANDARD.decode(&result.stdout_base64)?)?;
        stdout.flush()?;
        stderr.write_all(&STANDARD.decode(&result.stderr_base64)?)?;
        if result.stdout_truncated || result.stderr_truncated || !result.capture_complete {
            writeln!(
                stderr,
                "runanvil: output capture incomplete; use --json for details"
            )?;
            if result.termination == "exited" {
                return Ok(125);
            }
        }
    }
    Ok(match result.termination {
        "timedOut" => 124,
        "cancelled" => 130,
        _ => result
            .exit_code
            .and_then(|exit| u8::try_from(exit).ok())
            .unwrap_or(125),
    })
}
