// Consumed by standalone.py, as the library root of the pinned fastsh crate.
// Keep only the CLI run path. No MCP server, installer, UI or self-update.
#![allow(dead_code, unused_imports)]
mod args;
mod atomic_fs;
mod builtins_code;
mod builtins_text;
mod diff;
mod digest;
mod encoding;
mod hash_ops;
mod output;
mod runner_win;
mod shell;
mod web;
mod workspace_cache;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};

// UPSTREAM_HELPERS

pub fn run(cmd: String) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()?;
    let result: anyhow::Result<i32> = rt.block_on(async {
        let cwd: Option<String> = None;
        let timeout_ms = None;
        let quiet = true;
        // UPSTREAM_RUN
        Ok(out.exit_code)
    });
    rt.shutdown_timeout(std::time::Duration::from_millis(500));
    std::process::exit(result?);
}
