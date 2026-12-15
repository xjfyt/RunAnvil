#[cfg(windows)]
mod ls_names;
mod outline;
mod process_list;
mod smart_diff;
mod text_tools;

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, atomic::AtomicBool};

use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Parser, Subcommand, ValueEnum};
use runanvil::protocol::{self, Protocol};
use runanvil::runtime::{RunRequest, Runtime, RuntimeError};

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
    Capabilities {
        /// Group available commands by backend in compact JSON.
        #[arg(long)]
        compact: bool,
        /// Show at most six common argv examples, filtered by availability.
        #[arg(long, conflicts_with = "compact")]
        agent: bool,
    },
    /// Run a registered command with literal arguments.
    Exec {
        #[command(flatten)]
        flags: RunFlags,
        /// Permit documented pre-launch alternatives when the requested component is absent.
        #[arg(long, conflicts_with_all = ["host_supervised", "stdin"])]
        allow_fallback: bool,
        /// Forward caller stdin to a direct command (except fastsh).
        #[arg(long)]
        stdin: bool,
        /// Give output, timing and cancellation to an existing Windows host Job.
        #[arg(long, conflicts_with_all = ["stdin", "json", "timeout_ms", "max_output_bytes"])]
        host_supervised: bool,
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        argv: Vec<String>,
    },
    /// Run a trusted script with local user permissions.
    Run {
        #[command(flatten)]
        flags: RunFlags,
        #[arg(long, value_enum)]
        #[cfg_attr(windows, arg(default_value = "posix-subset"))]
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
        /// Permit documented pre-launch alternatives when the requested component is absent.
        #[arg(long, requires = "allow_execution")]
        allow_fallback: bool,
        /// Permit trusted scripts to call /bin/sh with local user permissions.
        #[cfg(unix)]
        #[arg(long, requires = "allow_execution")]
        allow_scripts: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Dialect {
    #[cfg(windows)]
    PosixSubset,
    #[cfg(unix)]
    Posix,
}

#[derive(Clone, Copy, ValueEnum)]
enum ServeProtocol {
    Stdio,
    Mcp,
    /// Exclusive workspace reader for a trusted 64-bit Windows host Job.
    Supervised,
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

#[cfg(runanvil_single)]
mod standalone;

fn main() -> std::process::ExitCode {
    #[cfg(runanvil_single)]
    if let Some(code) = standalone::dispatch() {
        return code;
    }
    // Child-only dispatch. Do not parse input paths as global CLI options.
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__worker")) {
        let args: Result<Vec<_>, _> = std::env::args_os()
            .skip(2)
            .map(|s| s.into_string())
            .collect();
        let result = match args.as_deref() {
            #[cfg(windows)]
            Ok([cmd, rest @ ..]) if cmd == "ls-names" => {
                if let Err(error) = ls_names::run(rest) {
                    let _ = writeln!(io::stderr().lock(), "ls --names: {error}");
                    std::process::exit(2);
                }
                Ok(())
            }
            Ok([cmd, rest @ ..]) if cmd == "smart-diff" => {
                let code = smart_diff::run(rest).unwrap_or_else(|error| {
                    let _ = writeln!(io::stderr().lock(), "diff --smart: {error}");
                    2
                });
                std::process::exit(code);
            }
            Ok([cmd, rest @ ..]) if cmd == "outline" => outline::run(rest),
            Ok([cmd, rest @ ..]) if cmd == "processes" => process_list::run(rest),
            Ok([cmd, rest @ ..])
                if matches!(
                    cmd.as_str(),
                    "slice" | "slice-batch" | "compact" | "compact-lines"
                ) =>
            {
                text_tools::run(cmd, rest)
            }
            _ => Err("invalid worker arguments".to_owned()),
        };
        if let Err(error) = result {
            let _ = writeln!(io::stderr().lock(), "{error}");
            std::process::exit(1);
        }
        return std::process::ExitCode::SUCCESS;
    }
    let Cli {
        components,
        root,
        command,
    } = Cli::parse();
    let json_error =
        matches!(&command, Command::Exec { flags, .. } | Command::Run { flags, .. } if flags.json);
    let code = match dispatch(components, root, command) {
        Ok(exit) => exit,
        Err(error) => {
            if json_error && let Some(failure) = error.downcast_ref::<RuntimeError>() {
                let mut details = failure.details();
                details["message"] = serde_json::json!(failure.message);
                let _ = writeln!(io::stderr().lock(), "{details}");
            } else {
                let _ = writeln!(io::stderr().lock(), "runanvil: {error}");
            }
            125
        }
    };
    std::process::exit(code as i32);
}

fn dispatch(
    components: Option<PathBuf>,
    root: Option<PathBuf>,
    command: Command,
) -> Result<u32, Box<dyn std::error::Error>> {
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
    let executable = std::env::current_exe()?;
    // A single-file installation must never discover adjacent unverified helpers.
    #[cfg(runanvil_single)]
    if components.is_some() {
        return Err("standalone runtime does not accept --components".into());
    }
    #[cfg(not(runanvil_single))]
    let default_components = executable
        .parent()
        .map(|dir| dir.join("components"))
        .filter(|dir| dir.join("manifest.json").is_file());
    #[cfg(not(runanvil_single))]
    let components = components.as_deref().or(default_components.as_deref());
    #[cfg(runanvil_single)]
    let components = None;
    let open = || Runtime::open(components, root.as_deref())?.with_worker(&executable);
    match command {
        Command::Capabilities { compact, agent } => {
            let runtime = open()?;
            let mut stdout = io::stdout().lock();
            if agent {
                serde_json::to_writer(&mut stdout, &runtime.agent_capabilities())?;
            } else if compact {
                serde_json::to_writer(&mut stdout, &runtime.compact_capabilities())?;
            } else {
                serde_json::to_writer_pretty(&mut stdout, &runtime.capabilities())?;
            }
            writeln!(stdout)?;
            Ok(0)
        }
        Command::Exec {
            flags,
            argv,
            stdin,
            host_supervised,
            allow_fallback,
        } => {
            let plan = Runtime::plan_args(argv.clone())?;
            let mut runtime =
                Runtime::open_for_plan(components, root.as_deref(), &plan, host_supervised)?
                    .with_worker(&executable)?;
            if allow_fallback {
                runtime = runtime.with_cli_fallback(components, &plan)?;
            }
            if host_supervised {
                return Ok(runtime.execute_host_supervised(argv, flags.cwd.as_deref())?);
            }
            run(&runtime, flags, Some(argv), None, stdin).map(u32::from)
        }
        Command::Run {
            flags,
            dialect,
            script,
        } => {
            let runtime = Runtime::open_for_script(components, root.as_deref())?;
            let runtime = match dialect {
                #[cfg(windows)]
                Dialect::PosixSubset => runtime,
                #[cfg(unix)]
                Dialect::Posix => runtime.with_posix_scripts(),
            };
            run(&runtime, flags, None, Some(script), false).map(u32::from)
        }
        Command::Serve {
            protocol,
            allow_execution,
            allow_fallback,
            #[cfg(unix)]
            allow_scripts,
        } => {
            let mode = match protocol {
                ServeProtocol::Stdio => Protocol::JsonRpc,
                ServeProtocol::Mcp => Protocol::Mcp,
                ServeProtocol::Supervised => {
                    if !allow_execution || allow_fallback {
                        return Err(
                            "serve supervised requires --allow-execution without --allow-fallback"
                                .into(),
                        );
                    }
                    #[cfg(unix)]
                    if allow_scripts {
                        return Err("serve supervised does not accept --allow-scripts".into());
                    }
                    return runanvil::supervised::serve(components, root.as_deref(), &executable);
                }
            };
            let runtime = open()?;
            let runtime = if allow_fallback {
                runtime.with_fallback()
            } else {
                runtime
            };
            #[cfg(unix)]
            let runtime = if allow_scripts {
                runtime.with_posix_scripts()
            } else {
                runtime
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
        if let Some(route) = &result.fallback {
            writeln!(
                stderr,
                "runanvil: {} unavailable, selected {} ({}) before launch",
                route.requested, route.selected, result.backend
            )?;
        }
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
