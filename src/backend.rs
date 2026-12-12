//! Registry and deterministic routing for the registered command set.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;

use serde_json::{Value, json};

use crate::component::ComponentId;

/// Windows Coreutils selectors. Exclude the installer manager and model `[`
/// as a separate spelling of `test` requiring its closing bracket.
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
    "b2sum",
    "base32",
    "basenc",
    "cksum",
    "comm",
    "csplit",
    "expr",
    "factor",
    "fmt",
    "fold",
    "link",
    "numfmt",
    "od",
    "pathchk",
    "pr",
    "ptx",
    "sha1sum",
    "sha224sum",
    "sha384sum",
    "sha512sum",
    "shuf",
    "sum",
    "tsort",
    "unexpand",
    "uptime",
];

/// Commands offered by the pinned fastsh component in argv mode.
/// These use the backend's documented command subsets.
pub const FASTSH_COMMANDS: &[&str] = &[
    "sed", "awk", "jq", "iconv", "rg", "fd", "diff", "outline", "slice", "compact",
];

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
    #[cfg(unix)]
    PosixShell(String),
    Native {
        command: NativeCommand,
        args: Vec<String>,
    },
    System {
        name: String,
        args: Vec<OsString>,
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
            #[cfg(unix)]
            return Ok(Plan::PosixShell(script));
            #[cfg(not(unix))]
            Ok(fastsh_plan(script))
        }
    }
}

/// Always run non-interactively with diff-style exits. Never forward configuration
/// commands, arbitrary flags or ambiguous git external-diff argument lists.
fn omnidiff_plan(args: &[String]) -> Result<Plan, PlanError> {
    let usage = || PlanError::invalid("omnidiff [--json | --context 0..20] [--] BEFORE AFTER");
    let (mut options, inputs) = match args {
        [flag, rest @ ..] if flag == "--json" => (vec!["--mode", "json"], rest),
        [flag, value, rest @ ..] if flag == "--context" => {
            if !value.bytes().all(|b| b.is_ascii_digit())
                || !value.parse::<u8>().is_ok_and(|n| n <= 20)
            {
                return Err(usage());
            }
            (vec!["--context", value.as_str()], rest)
        }
        _ => (vec!["--context", "1"], args),
    };
    let [before, after] = (match inputs {
        [sep, paths @ ..] if sep == "--" => paths,
        _ if inputs.iter().any(|name| name.starts_with('-')) => return Err(usage()),
        _ => inputs,
    }) else {
        return Err(usage());
    };
    if [before, after]
        .iter()
        .any(|name| name.is_empty() || name.as_str() == "-")
    {
        return Err(usage());
    }
    if options[0] == "--context" {
        options.extend(["--headless", "--color", "never", "--layout", "stacked"]);
    }
    options.extend(["--minimal", "--exit-code", "--", before, after]);
    Ok(Plan::External {
        component: ComponentId::Omnidiff,
        args: options.into_iter().map(OsString::from).collect(),
    })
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

    if name == "omnidiff" {
        return omnidiff_plan(args);
    }
    let direct = match name.as_ref() {
        "ripgrep" => Some(ComponentId::Ripgrep),
        "rg" if cfg!(unix) => Some(ComponentId::Ripgrep),
        "fd" if cfg!(unix) => Some(ComponentId::Fd),
        "jq" if cfg!(unix) => Some(ComponentId::Jq),
        _ => ComponentId::EXTRAS
            .iter()
            .copied()
            .find(|id| id.name() == name.as_ref()),
    };
    if let Some(component) = direct {
        return Ok(Plan::External {
            component,
            args: argv.into_iter().skip(1).map(OsString::from).collect(),
        });
    }
    if cfg!(unix) {
        if is_system_name(&name) {
            return Ok(Plan::System {
                name: name.into_owned(),
                args: argv.into_iter().skip(1).map(OsString::from).collect(),
            });
        }
        return Err(PlanError {
            code: "unknown_command",
            message: format!("unregistered argv command: {name}"),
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
        let capacity = name.len() + args.iter().map(|arg| arg.len() + 3).sum::<usize>();
        let mut script = String::with_capacity(capacity);
        script.push_str(&name);
        for arg in args {
            script.push_str(" '");
            let mut rest = arg.as_str();
            while let Some((head, tail)) = rest.split_once('\'') {
                script.push_str(head);
                script.push_str("'\\''");
                rest = tail;
            }
            script.push_str(rest);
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

/// Only use the system's standard directories. Never inherit the client's PATH.
const UNIX_EXTRA: &[&str] = &[
    "awk", "sed", "diff", "iconv", "file", "tar", "gzip", "gunzip", "unzip", "zip", "strings",
    "hexdump", "cmp", "patch", "shasum", "which", "uname", "whoami", "id",
];

fn is_system_name(name: &str) -> bool {
    name == "[" || COREUTILS_COMMANDS.contains(&name) || UNIX_EXTRA.contains(&name)
}

pub(crate) fn system_program(name: &str) -> Option<std::path::PathBuf> {
    if !cfg!(unix) || !is_system_name(name) {
        return None;
    }
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    ["/usr/bin", "/bin"]
        .iter()
        .map(|dir| std::path::Path::new(dir).join(name))
        .find(|path| {
            path.metadata().is_ok_and(|meta| {
                #[cfg(unix)]
                {
                    meta.is_file() && meta.permissions().mode() & 0o111 != 0
                }
                #[cfg(not(unix))]
                {
                    meta.is_file()
                }
            })
        })
}

/// The script interpreter is fixed independently of argv and the caller's PATH.
pub(crate) fn posix_shell() -> Option<&'static std::path::Path> {
    #[cfg(unix)]
    {
        const SH: &std::ffi::CStr = c"/bin/sh";
        let path = std::path::Path::new(SH.to_str().unwrap());
        // SAFETY: SH is a static NUL-terminated string.
        (path.is_file() && unsafe { libc::access(SH.as_ptr(), libc::X_OK) } == 0).then_some(path)
    }
    #[cfg(not(unix))]
    None
}

fn unix_capabilities() -> Value {
    let mut commands: Vec<_> = COREUTILS_COMMANDS.iter().chain(UNIX_EXTRA)
        .map(|&name| {
            let mut entry = json!({"name":name, "backend":"system","origin":"system","available":system_program(name).is_some()});
            if matches!(name,"echo"|"true"|"false") {
                entry["nativeFastPath"] = json!(if name=="echo" { "literal arguments without leading hyphens or backslashes" } else { "no arguments" });
            }
            entry
        }).collect();
    commands.extend([
        json!({"name":"ripgrep","backend":"ripgrep","origin":"BurntSushi/ripgrep"}),
        json!({"name":"rg","backend":"ripgrep","origin":"BurntSushi/ripgrep"}),
        json!({"name":"fd","backend":"fd","origin":"sharkdp/fd"}),
        json!({"name":"jq","backend":"jq","origin":"jqlang/jq"}),
    ]);
    json!({
        "commands": commands,
        "dialects": if posix_shell().is_some() { &["argv", "posix"][..] } else { &["argv"][..] },
        "posix": {
            "backend":"sh",
            "support":"system /bin/sh",
            "requiresTrustedExecution":true,
        },
        "aliases":[{"name":"[","command":"test","requiresClosingBracket":true,"available":system_program("[").is_some()}],
    })
}

/// Describes registry semantics. The runtime adds availability from its verified bundle.
pub fn capabilities() -> Value {
    let mut registry = base_capabilities();
    let commands = registry["commands"].as_array_mut().expect("command list");
    for id in ComponentId::EXTRAS {
        let origin = match id {
            ComponentId::Goawk => "benhoyt/goawk",
            ComponentId::Astgrep => "ast-grep/ast-grep",
            ComponentId::Fdfind => "sharkdp/fd",
            ComponentId::Jqfull => "jqlang/jq",
            _ => unreachable!(),
        };
        commands
            .push(json!({"name":id.name(), "backend":id.name(), "origin":origin, "optional":true}));
    }
    commands.push(json!({
        "name":"omnidiff", "backend":"omnidiff", "origin":"ivankovic/omnidiff",
        "optional":true, "installation":"separate",
        "usage":"omnidiff [--json | --context 0..20] [--] BEFORE AFTER",
        "exitCodes":{"0":"equal","1":"different","2":"error"},
    }));
    registry
}

fn base_capabilities() -> Value {
    if cfg!(unix) {
        return unix_capabilities();
    }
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
        .chain([json!({"name":"ripgrep","backend":"ripgrep","origin":"BurntSushi/ripgrep"})])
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
    #[cfg(windows)]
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
    #[cfg(windows)]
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
    #[cfg(windows)]
    fn raw_posix_is_passed_unchanged() {
        let script = "  printf '%s' '1' | wc -c\n";
        let args = external_arguments(
            plan(Invocation::Posix(script.into())).unwrap(),
            ComponentId::Fastsh,
        );
        assert_eq!(args, ["run", "--quiet", "--", script]);
    }

    #[test]
    #[cfg(windows)]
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
    #[cfg(windows)]
    fn registry_contains_all_supported_commands_without_overlapping_names() {
        assert_eq!(COREUTILS_COMMANDS.len(), 78);
        assert_eq!(FASTSH_COMMANDS.len(), 10);
        let catalog = capabilities();
        let commands = catalog["commands"].as_array().unwrap();
        let unique_names: std::collections::HashSet<_> = commands
            .iter()
            .map(|entry| entry["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            unique_names.len(),
            COREUTILS_COMMANDS.len() + FASTSH_COMMANDS.len() + 2 + ComponentId::EXTRAS.len()
        );
        for entry in commands {
            let name = entry["name"].as_str().unwrap();
            let Plan::External { component, .. } = plan(if name == "omnidiff" {
                argv(&[name, "before", "after"])
            } else {
                argv(&[name, "--help"])
            })
            .unwrap() else {
                panic!("expected a registered external command for {name}");
            };
            assert_eq!(entry["backend"], component.name(), "{name}");
        }
        assert!(!unique_names.contains("coreutils-manager"));
    }

    #[test]
    fn omnidiff_has_only_bounded_two_file_modes() {
        let args = external_arguments(
            plan(argv(&["omnidiff", "--json", "--", "-a", "b c"])).unwrap(),
            ComponentId::Omnidiff,
        );
        assert_eq!(
            args,
            [
                "--mode",
                "json",
                "--minimal",
                "--exit-code",
                "--",
                "-a",
                "b c"
            ]
        );
        for input in [
            &["omnidiff", "--context", "21", "a", "b"][..],
            &["omnidiff", "--json", "--context", "1", "a", "b"],
            &["omnidiff", "--review", "b"],
            &["omnidiff", "--", "-", "b"],
            &["omnidiff", "a", "b", "c"],
        ] {
            assert!(matches!(plan(argv(input)), Err(error) if error.code == "invalid_invocation"));
        }
    }

    #[test]
    fn ripgrep_keeps_argv_without_shell_translation() {
        let args = external_arguments(
            plan(argv(&["ripgrep", "--json", "a'b", "中文 空格"])).unwrap(),
            ComponentId::Ripgrep,
        );
        assert_eq!(args, ["--json", "a'b", "中文 空格"]);
    }

    #[cfg(unix)]
    #[test]
    fn unix_registry_resolves_only_known_commands_and_fixed_paths() {
        let caps = capabilities();
        for entry in caps["commands"].as_array().unwrap() {
            let name = entry["name"].as_str().unwrap();
            let args = if name == "omnidiff" {
                argv(&[name, "a b", "c"])
            } else {
                argv(&[name, "a b"])
            };
            match plan(args).unwrap() {
                Plan::System { name: actual, args } => {
                    assert_eq!(actual, name);
                    assert_eq!(args, ["a b"]);
                    assert_eq!(entry["backend"], "system");
                }
                Plan::External { component, .. } => assert_eq!(component.name(), entry["backend"]),
                Plan::Native { .. } => assert_eq!(name, "echo"),
                Plan::PosixShell(_) => panic!("argv must never select a shell"),
            }
        }
        assert!(system_program("/tmp/cat").is_none());
        assert!(system_program("sh").is_none());
        assert!(system_program("cat").unwrap().is_absolute());
        assert!(plan(argv(&["sh", "-c", "ls"])).is_err());
        assert!(
            matches!(plan(Invocation::Posix("ls".into())), Ok(Plan::PosixShell(script)) if script == "ls")
        );
        assert_eq!(posix_shell(), Some(std::path::Path::new("/bin/sh")));
        assert_eq!(caps["dialects"], json!(["argv", "posix"]));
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
