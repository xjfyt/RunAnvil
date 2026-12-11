//! Registry and deterministic routing for the registered command set.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;

use serde_json::{Value, json};

use crate::component::ComponentId;

/// Commands in the MiWork Microsoft Coreutils 2026.9.3 compatibility set.
/// The executable selector remains the default backend for every command here.
pub const COREUTILS_COMMANDS: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "touch",
    "mkdir",
    "rmdir",
    "cp",
    "mv",
    "rm",
    "pwd",
    "dirname",
    "basename",
    "realpath",
    "readlink",
    "ln",
    "unlink",
    "mktemp",
    "grep",
    "find",
    "xargs",
    "sort",
    "uniq",
    "cut",
    "tr",
    "wc",
    "tee",
    "split",
    "join",
    "paste",
    "echo",
    "printf",
    "yes",
    "true",
    "false",
    "test",
    "sha256sum",
    "md5sum",
    "base64",
    "df",
    "du",
    "date",
    "sleep",
    "hostname",
    "nproc",
    "arch",
    "env",
    "printenv",
    "stat",
    "seq",
    "nl",
    "tac",
    "truncate",
];

/// Commands offered by the pinned fastsh component in argv mode.
/// These use the backend's documented command subsets.
pub const FASTSH_COMMANDS: &[&str] = &["sed", "awk", "jq", "iconv", "rg", "fd", "diff"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Invocation {
    Argv(Vec<String>),
    Posix(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCommand {
    Echo,
    True,
    False,
}

pub enum Plan {
    Native {
        command: NativeCommand,
        args: Vec<String>,
    },
    External {
        component: ComponentId,
        args: Vec<OsString>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanError {
    pub code: &'static str,
    pub message: String,
}

impl PlanError {
    fn invalid(message: &str) -> Self {
        Self {
            code: "invalid_invocation",
            message: message.into(),
        }
    }
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for PlanError {}

/// Produce a plan before spawning a process. Once selected, its backend also owns failures.
pub fn plan(invocation: Invocation) -> Result<Plan, PlanError> {
    match invocation {
        Invocation::Argv(argv) => plan_argv(argv),
        Invocation::Posix(script) => {
            if script.trim().is_empty() {
                return Err(PlanError::invalid("POSIX script must not be empty"));
            }
            if script.contains('\0') {
                return Err(PlanError::invalid("POSIX script contains a NUL character"));
            }
            Ok(fastsh_plan(script))
        }
    }
}

fn plan_argv(mut argv: Vec<String>) -> Result<Plan, PlanError> {
    let Some(requested) = argv.first() else {
        return Err(PlanError::invalid("argv must contain a command name"));
    };
    if requested.is_empty() {
        return Err(PlanError::invalid("command name must not be empty"));
    }
    if argv.iter().any(|arg| arg.contains('\0')) {
        return Err(PlanError::invalid("argv contains a NUL character"));
    }

    let name = normalized_name(requested);
    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if !valid_name && name != "[" {
        return Err(PlanError::invalid(
            "argv requires a registered command name",
        ));
    }

    let args = &argv[1..];
    let native = match name.as_ref() {
        "echo"
            if args
                .iter()
                .all(|arg| !arg.starts_with('-') && !arg.contains('\\')) =>
        {
            Some(NativeCommand::Echo)
        }
        "true" if args.is_empty() => Some(NativeCommand::True),
        "false" if args.is_empty() => Some(NativeCommand::False),
        _ => None,
    };
    if let Some(command) = native {
        return Ok(Plan::Native {
            command,
            args: argv.split_off(1),
        });
    }

    if COREUTILS_COMMANDS.contains(&name.as_ref()) || name == "[" {
        let selector = OsString::from(name.as_ref());
        // Microsoft Coreutils chooses DOS sort for ambiguous argv according to
        // an installer registry value. Explicit delimiters, options and legacy
        // +n positions already select the backend through its own heuristic.
        let ambiguous_sort = cfg!(windows)
            && name == "sort"
            && !args.iter().any(|arg| has_sort_dialect_indicator(arg));
        let args = std::iter::once(selector)
            .chain(ambiguous_sort.then(|| OsString::from("--")))
            .chain(argv.into_iter().skip(1).map(OsString::from))
            .collect();
        return Ok(Plan::External {
            component: ComponentId::Coreutils,
            args,
        });
    }

    if FASTSH_COMMANDS.contains(&name.as_ref()) {
        // fastsh's CLI speaks shell text. Quote each argument to preserve it
        // literally, including embedded quotes and newlines.
        let mut script = name.into_owned();
        for arg in args {
            script.push(' ');
            script.push('\'');
            script.push_str(&arg.replace('\'', "'\\''"));
            script.push('\'');
        }
        return Ok(fastsh_plan(script));
    }

    Err(PlanError {
        code: "unknown_command",
        message: format!("unregistered argv command: {name}"),
    })
}

fn has_sort_dialect_indicator(arg: &str) -> bool {
    matches!(
        arg.as_bytes(),
        [b'/' | b'-', _, ..] | [b'+', b'0'..=b'9', ..]
    )
}

fn normalized_name(requested: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        let mut lowered = requested.to_ascii_lowercase();
        if let Some(base) = lowered.strip_suffix(".exe") {
            lowered.truncate(base.len());
        }
        return Cow::Owned(lowered);
    }
    Cow::Borrowed(requested)
}

fn fastsh_plan(script: String) -> Plan {
    Plan::External {
        component: ComponentId::Fastsh,
        args: vec!["run".into(), "--quiet".into(), "--".into(), script.into()],
    }
}

/// Describes registry semantics. The runtime adds availability from its verified bundle.
pub fn capabilities() -> Value {
    let commands: Vec<_> = COREUTILS_COMMANDS
        .iter()
        .map(|name| {
            let native_fast_path = match *name {
                "echo" => Some("literal arguments without leading hyphens or backslashes"),
                "true" | "false" => Some("no arguments"),
                _ => None,
            };
            json!({
                "name": name,
                "backend": ComponentId::Coreutils,
                "origin": "microsoft/coreutils",
                "nativeFastPath": native_fast_path,
            })
        })
        .chain(FASTSH_COMMANDS.iter().map(|name| {
            json!({
                "name": name,
                "backend": ComponentId::Fastsh,
                "origin": "QwinkleTee/fastsh",
                "argumentSupport": "pinned fastsh subset",
            })
        }))
        .collect();
    json!({
        "dialects": ["argv", "posix-subset"],
        "commands": commands,
        "aliases": [{ "name": "[", "command": "test", "requiresClosingBracket": true }],
        "windowsArgvNames": { "caseInsensitive": true, "exeSuffixAllowed": true },
        "posix": {
            "backend": ComponentId::Fastsh,
            "support": "pinned fastsh POSIX subset",
            "requiresTrustedExecution": true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(args: &[&str]) -> Invocation {
        Invocation::Argv(args.iter().copied().map(str::to_owned).collect())
    }

    fn external_arguments(plan: Plan, expected: ComponentId) -> Vec<OsString> {
        let Plan::External { component, args } = plan else {
            panic!("expected an external command plan");
        };
        assert_eq!(
            std::mem::discriminant(&component),
            std::mem::discriminant(&expected)
        );
        args
    }

    #[test]
    fn overlapping_commands_keep_coreutils_arguments_and_bracket_selector() {
        for (name, flags) in [
            ("find", ["-printf", "%f\\n"]),
            ("[", ["-n", "]"]),
            ("sort", ["--", "-file"]),
        ] {
            let args = external_arguments(
                plan(argv(&[name, flags[0], flags[1]])).unwrap(),
                ComponentId::Coreutils,
            );
            assert_eq!(args, [name, flags[0], flags[1]]);
        }
    }

    #[test]
    fn literal_argv_is_quoted_before_passage_to_fastsh() {
        let args = external_arguments(
            plan(argv(&[
                "awk",
                "$2 == \"a'b\" { print $1 }",
                "中文 空格.txt",
                "",
            ]))
            .unwrap(),
            ComponentId::Fastsh,
        );
        assert_eq!(
            args,
            [
                "run",
                "--quiet",
                "--",
                r#"awk '$2 == "a'\''b" { print $1 }' '中文 空格.txt' ''"#
            ]
        );
    }

    #[test]
    fn raw_posix_is_passed_unchanged() {
        let script = "  printf '%s' '1' | wc -c\n";
        let args = external_arguments(
            plan(Invocation::Posix(script.into())).unwrap(),
            ComponentId::Fastsh,
        );
        assert_eq!(args, ["run", "--quiet", "--", script]);
    }

    #[test]
    fn native_fast_path_leaves_flag_and_help_behavior_to_coreutils() {
        let Plan::Native { command, args } = plan(argv(&["echo", "", "中文"])).unwrap() else {
            panic!("literal data should take the native echo path");
        };
        assert_eq!(command, NativeCommand::Echo);
        assert_eq!(args, ["", "中文"]);
        assert!(matches!(
            plan(argv(&["true"])).unwrap(),
            Plan::Native {
                command: NativeCommand::True,
                ..
            }
        ));
        assert!(matches!(
            plan(argv(&["false"])).unwrap(),
            Plan::Native {
                command: NativeCommand::False,
                ..
            }
        ));
        for (name, arg) in [("echo", "-n"), ("echo", r"a\b"), ("false", "--help")] {
            assert_eq!(
                external_arguments(plan(argv(&[name, arg])).unwrap(), ComponentId::Coreutils),
                [name, arg]
            );
        }
    }

    #[test]
    fn registry_contains_all_supported_commands_without_overlapping_names() {
        assert_eq!(COREUTILS_COMMANDS.len(), 53);
        let catalog = capabilities();
        let commands = catalog["commands"].as_array().unwrap();
        let unique_names: std::collections::HashSet<_> = commands
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            unique_names.len(),
            COREUTILS_COMMANDS.len() + FASTSH_COMMANDS.len()
        );
    }

    #[test]
    fn rejects_invalid_invocations_and_unknown_names() {
        for invocation in [
            argv(&[]),
            argv(&["", "anything"]),
            argv(&[".exe"]),
            argv(&["./echo"]),
            argv(&["echo", "NUL\0"]),
            Invocation::Posix(" \t \n".into()),
            Invocation::Posix("echo \0".into()),
        ] {
            let Err(error) = plan(invocation) else {
                panic!("invalid invocation was accepted");
            };
            assert_eq!(error.code, "invalid_invocation");
        }
        let Err(error) = plan(argv(&["custom"])) else {
            panic!("unregistered command was accepted");
        };
        assert_eq!(error.code, "unknown_command");
    }

    #[test]
    #[cfg(windows)]
    fn only_windows_accepts_case_insensitive_executable_names() {
        assert_eq!(
            external_arguments(
                plan(argv(&["FIND.ExE", "--help"])).unwrap(),
                ComponentId::Coreutils
            ),
            ["find", "--help"]
        );
        assert_eq!(
            external_arguments(
                plan(argv(&["[.exe", "-n", "]"])).unwrap(),
                ComponentId::Coreutils
            ),
            ["[", "-n", "]"]
        );
    }

    #[test]
    #[cfg(windows)]
    fn plain_sort_uses_gnu_when_the_upstream_heuristic_would_consult_registry() {
        for (input, expected) in [
            (vec!["sort"], vec!["sort", "--"]),
            (vec!["sort", "a.txt", "-"], vec!["sort", "--", "a.txt", "-"]),
            (vec!["sort", "a.txt", "-r"], vec!["sort", "a.txt", "-r"]),
            (vec!["sort", "/R", "a.txt"], vec!["sort", "/R", "a.txt"]),
            (vec!["sort", "+1", "a.txt"], vec!["sort", "+1", "a.txt"]),
        ] {
            let plan = plan(argv(&input)).unwrap();
            assert_eq!(external_arguments(plan, ComponentId::Coreutils), expected);
        }
    }
}
