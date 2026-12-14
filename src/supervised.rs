//! Serial, exclusive stream for a trusted Windows host. The host authorizes
//! each path and owns the Job for this connection and its current backend.

use std::io::{self, BufRead, Read, Write};
use std::path::Path;

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{process::StreamSink, runtime::Runtime};

const INPUT_LIMIT: u64 = 64 * 1024;
const CHUNK_SIZE: usize = 8192;
const FAILURE: u32 = 125;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    id: u64,
    argv: Vec<String>,
}

/// Run on one trusted host's private stdin/stdout. The verified installation
/// must stay immutable for this process's lifetime.
pub fn serve(
    components: Option<&Path>,
    root: Option<&Path>,
    executable: &Path,
) -> Result<u32, Box<dyn std::error::Error>> {
    let runtime = Runtime::open_workspace(components, root)?.with_worker(executable)?;
    Ok(session(
        io::stdin().lock(),
        io::stdout().lock(),
        |argv, stream| {
            runtime
                .execute_host(argv, None, Some(stream))
                .map_err(|err| err.to_string())
        },
    )?)
}

fn send(out: &mut impl Write, frame: Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(&frame)?;
    bytes.push(b'\n');
    out.write_all(&bytes)?;
    out.flush()
}

fn fail(out: &mut impl Write, id: u64, message: &str) -> io::Result<u32> {
    send(out, json!({"type":"error","id":id,"message":message}))?;
    Ok(FAILURE)
}

fn session(
    mut input: impl BufRead,
    mut output: impl Write,
    mut execute: impl FnMut(Vec<String>, &mut StreamSink<'_>) -> Result<u32, String>,
) -> io::Result<u32> {
    send(
        &mut output,
        json!({"type":"ready","version":1,"profile":"workspace-readonly"}),
    )?;
    let mut last_id = 0;
    let mut last_code = 0;
    let mut line = Vec::new();
    loop {
        // No input thread: a host closing stdin during a foreground-to-background
        // handoff cannot interrupt an in-flight command or discard its output.
        line.clear();
        match input
            .by_ref()
            .take(INPUT_LIMIT)
            .read_until(b'\n', &mut line)
        {
            Ok(0) => return Ok(last_code),
            Err(_) => return fail(&mut output, 0, "failed to read a request"),
            Ok(_) if !line.ends_with(b"\n") => {
                return fail(
                    &mut output,
                    0,
                    "expected a newline-terminated request within 64 KiB",
                );
            }
            Ok(_) => {}
        }
        // Derived serde structs also accept positional arrays. Require an object.
        let request = line
            .trim_ascii_start()
            .starts_with(b"{")
            .then(|| serde_json::from_slice::<Request>(&line).ok())
            .flatten();
        let Some(Request { id, argv }) = request else {
            let id = serde_json::from_slice::<Value>(&line)
                .ok()
                .and_then(|value| value.get("id")?.as_u64())
                .unwrap_or(0);
            return fail(&mut output, id, "expected exactly {id, argv}");
        };
        if id <= last_id {
            return fail(
                &mut output,
                id,
                "id must be a strictly increasing positive integer",
            );
        }
        if !allowed(&argv) {
            return fail(
                &mut output,
                id,
                "command outside the workspace-readonly profile",
            );
        }
        let mut transport_failed = false;
        let result = execute(argv, &mut |kind, bytes| {
            // A single complete file path may span several transport frames.
            for chunk in bytes.chunks(CHUNK_SIZE) {
                send(
                    &mut output,
                    json!({"type":kind,"id":id,"data":STANDARD.encode(chunk)}),
                )
                .inspect_err(|_| transport_failed = true)?;
            }
            Ok(())
        });
        if transport_failed {
            // A partially written frame cannot safely be followed by another frame.
            return Ok(FAILURE);
        }
        last_code = match result {
            Ok(code) => code,
            Err(message) => return fail(&mut output, id, &message),
        };
        send(&mut output, json!({"type":"exit","id":id,"code":last_code}))?;
        last_id = id;
    }
}

fn allowed(argv: &[String]) -> bool {
    let Some((name, args)) = argv.split_first() else {
        return false;
    };
    match (name.as_str(), args) {
        ("compact", [file]) => operand(file),
        ("diff", [smart, old, new]) => smart == "--smart" && operand(old) && operand(new),
        ("slice", [batch, context, zero, parts @ ..]) => {
            batch == "--batch"
                && context == "-C"
                && zero == "0"
                && (1..=32).contains(&parts.len())
                && parts.iter().all(|part| range(part))
        }
        ("outline", [symbols, rest @ ..]) => symbols == "--symbols" && listing(rest, true),
        ("files", [ignore, depth, one, rest @ ..]) => {
            ignore == "--no-ignore" && depth == "--max-depth" && one == "1" && listing(rest, false)
        }
        _ => false,
    }
}

fn positive(raw: &str) -> Option<u32> {
    raw.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| raw.parse().ok())
        .flatten()
        .filter(|n| *n > 0)
}

fn range(raw: &str) -> bool {
    let Some((file, lines)) = raw.rsplit_once(':') else {
        return false;
    };
    let (first, last) = lines.split_once('-').unwrap_or((lines, lines));
    operand(file)
        && positive(first)
            .zip(positive(last))
            .is_some_and(|(a, b)| a <= b)
}

fn listing(mut args: &[String], outline: bool) -> bool {
    let sorted = !outline && matches!(args, [sort, key, ..] if sort == "--sort" && key == "path");
    if sorted {
        args = &args[2..];
    }
    let mut bounded = false;
    let mut filtered = false;
    while let [flag, tail @ ..] = args {
        if !flag.starts_with('-') {
            break;
        }
        if flag == "--quiet" && !outline && !bounded && !sorted {
            bounded = true;
            args = tail;
            continue;
        }
        let [value, rest @ ..] = tail else {
            return false;
        };
        if value.is_empty() || value.starts_with("--") || value.chars().any(char::is_control) {
            return false;
        }
        match flag.as_str() {
            "--limit" if !bounded => {
                let max = if outline { 100 } else { 1024 };
                if positive(value).is_none_or(|n| n > max) {
                    return false;
                }
                bounded = true;
            }
            "--contains" if outline && !filtered && value.len() <= 200 => filtered = true,
            "--ext" if !outline && !filtered && crate::files::valid_extension(value) => {
                filtered = true
            }
            _ => return false,
        }
        args = rest;
    }
    match args {
        [] => !outline,
        [path] if !outline && path == "." => true,
        [path] => operand(path),
        _ => false,
    }
}

// Use Windows spelling rules even in portable protocol tests. This screens
// argv syntax only. The host must check permissions, links and directory entries.
pub(crate) fn operand(raw: &str) -> bool {
    !raw.is_empty()
        && !raw.starts_with(['-', '/', '\\'])
        && !raw.contains([
            '*', '?', ':', '<', '>', '|', '"', '$', '[', ']', '%', '!', '^', '`',
        ])
        && !raw.chars().any(char::is_control)
        && raw.split(['/', '\\']).all(|part| {
            if part.is_empty() || part.ends_with(['.', ' ']) {
                return false;
            }
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .trim_end()
                .to_ascii_uppercase();
            !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !stem
                    .strip_prefix("COM")
                    .or_else(|| stem.strip_prefix("LPT"))
                    .is_some_and(|suffix| {
                        matches!(
                            suffix,
                            "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                        )
                    })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accepts(raw: &str) -> bool {
        allowed(
            &raw.split_ascii_whitespace()
                .map(String::from)
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn allow_only_explicit_one_level_listings_and_readers() {
        for cmd in [
            "files --no-ignore --max-depth 1 --sort path --ext .d.ts --limit 1024 src",
            "files --no-ignore --max-depth 1 --quiet --ext -draft .",
            "outline --symbols --contains -foo --limit 100 src/foo.rs",
            "slice --batch -C 0 src/a:1-2 src/a:3 b:4294967295",
            "compact 目录/输入.log",
            "diff --smart src/a src/b",
        ] {
            assert!(accepts(cmd), "{cmd}");
        }
        for cmd in [
            "",
            "__worker outline a",
            "echo hello",
            "files",
            "files --no-ignore --max-depth 2",
            "files --no-ignore --max-depth 1 --ext *.rs",
            "files --no-ignore --max-depth 1 --quiet --limit 1",
            "files --no-ignore --max-depth 1 --sort path --quiet",
            "files --no-ignore --max-depth 1 --limit 1025",
            "files --no-ignore --max-depth 1 --ext rs --ext js",
            "files --no-ignore --max-depth 1 a b",
            "outline a",
            "outline --symbols --limit 101 a",
            "outline --symbols --contains --limit a",
            "outline --symbols --contains x --contains y a",
            "slice a:1",
            "slice --batch -C 1 a:1",
            "slice --batch -C 0 a:0",
            "slice --batch -C 0 a:2-1",
            "slice --batch -C 0 a:4294967296",
            "diff a b",
            "diff --smart -- a b",
            "compact a b",
        ] {
            assert!(!accepts(cmd), "{cmd}");
        }
        for path in [
            "-a",
            "..",
            ".\\abc",
            "a/../b",
            "a\\..\\b",
            "/root",
            "\\\\host\\file",
            "C:x",
            "x:stream",
            "NUL.txt",
            "com1",
            "foo.",
            "foo \\",
            "name\0",
            "a\nb",
            "$env",
        ] {
            assert!(!operand(path), "{path:?}");
        }
        assert!(!accepts(&format!(
            "slice --batch -C 0{}",
            " a:1".repeat(33)
        )));
    }

    fn frames(bytes: &[u8]) -> Vec<Value> {
        assert!(bytes.ends_with(b"\n"));
        std::str::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    const VALID: &str = "{\"id\":8,\"argv\":[\"compact\",\"log\"]}\n";

    #[test]
    fn invalid_request_is_terminal_before_dispatch() {
        for row in [
            "not json",
            "[]",
            r#"[1,["compact","log"]]"#,
            r#"{"id":1,"script":"true"}"#,
            r#"{"id":1,"argv":["compact","log"],"cwd":"."}"#,
            r#"{"id":1,"argv":["compact","log"],"script":null}"#,
            r#"{"id":0,"argv":["compact","log"]}"#,
            r#"{"id":1,"id":2,"argv":["compact","log"]}"#,
            r#"{"id":1,"argv":["compact","log"],"timeoutMs":10}"#,
            r#"{"id":1,"argv":["cat","log"]}"#,
        ] {
            let input = format!("{row}\n{VALID}");
            let mut out = Vec::new();
            assert_eq!(
                session(input.as_bytes(), &mut out, |_, _| panic!()).unwrap(),
                FAILURE
            );
            let replies = frames(&out);
            assert_eq!(replies.len(), 2);
            assert_eq!(replies[1]["type"], "error");
        }
        for row in [
            VALID.trim_end().to_owned(),
            format!("{}{}", " ".repeat(INPUT_LIMIT as usize), VALID),
        ] {
            let mut out = Vec::new();
            assert_eq!(
                session(row.as_bytes(), &mut out, |_, _| panic!()).unwrap(),
                FAILURE
            );
            assert_eq!(frames(&out)[1]["type"], "error");
        }
    }

    #[test]
    fn duplicate_id_and_backend_error_never_replay() {
        for backend_error in [false, true] {
            let mut out = Vec::new();
            let mut calls = 0;
            let code = session(VALID.repeat(2).as_bytes(), &mut out, |_, _| {
                calls += 1;
                if backend_error {
                    Err("unavailable".to_owned())
                } else {
                    Ok(1)
                }
            })
            .unwrap();
            assert_eq!((code, calls), (FAILURE, 1));
            let replies = frames(&out);
            assert_eq!(replies.len(), if backend_error { 2 } else { 3 });
            assert_eq!(replies.last().unwrap()["type"], "error");
            assert_eq!(replies.last().unwrap()["id"], 8);
        }
    }

    #[test]
    fn binary_streams_are_chunked_before_the_full_width_status() {
        let mut out = Vec::new();
        let payload = vec![255; CHUNK_SIZE * 2 + 1];
        let code = session(VALID.as_bytes(), &mut out, |_, emit| {
            emit("stdout", &payload).unwrap();
            emit("stderr", b"\0\xff").unwrap();
            Ok(u32::MAX)
        })
        .unwrap();
        assert_eq!(code, u32::MAX);
        let replies = frames(&out);
        assert_eq!(replies.len(), 6);
        for (r, chunk) in replies[1..4].iter().zip(payload.chunks(CHUNK_SIZE)) {
            assert_eq!(
                *r,
                json!({"type":"stdout","id":8,"data":STANDARD.encode(chunk)})
            );
        }
        assert_eq!(replies[4], json!({"type":"stderr","id":8,"data":"AP8="}));
        assert_eq!(replies[5], json!({"type":"exit","id":8,"code":u32::MAX}));
    }
}
