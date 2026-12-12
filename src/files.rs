//! List workspace paths with the packaged ripgrep, without searching file contents or building an index.

use std::ffi::OsString;

const USAGE: &str = "files [--ext EXT]... [--glob NAME]... [--exclude GLOB]... [--hidden] [--no-ignore] [--max-depth N] [--sort path|modified] [--reverse] [--null] [--quiet | --limit N] [--] [DIR ...]";

pub(crate) struct Arguments {
    pub args: Vec<OsString>,
    /// Maximum path count and whether the caller requested NUL delimiters.
    pub limit: Option<(usize, bool)>,
}

fn directory(path: &str) -> Result<OsString, &'static str> {
    // Keep the same spelling rules even when a request moves between Unix and Windows.
    if path.is_empty()
        || path == "-"
        || path.starts_with(['/', '\\'])
        || path.contains(':')
        || path
            .split(['/', '\\'])
            .any(|part| part == ".." || part.eq_ignore_ascii_case(".git"))
    {
        return Err("files expects relative workspace directories without '..' or '.git'");
    }
    // An explicit file would bypass ripgrep's ignore and type filters.
    let mut dir = OsString::from(path);
    if !path.ends_with('/') {
        dir.push("/");
    }
    Ok(dir)
}

pub(crate) fn valid_extension(value: &str) -> bool {
    value
        .strip_prefix('.')
        .unwrap_or(value)
        .split('.')
        .all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '+'))
        })
}

pub(crate) fn arguments(args: &[String]) -> Result<Arguments, &'static str> {
    let mut flags: Vec<OsString> = [
        "--no-config",
        "--files",
        "--no-require-git",
        "--no-ignore-global",
        "--path-separator=/",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let mut roots = Vec::new();
    let mut sort = None;
    let mut depth = None;
    let mut limit = None;
    let mut null = false;
    let mut reverse = false;
    let mut quiet = false;
    let mut hidden = false;
    let mut filtered = false;
    let mut positional = false;
    let mut args = args.iter().map(String::as_str);

    while let Some(arg) = args.next() {
        if positional || !arg.starts_with('-') {
            roots.push(directory(arg)?);
            continue;
        }
        let mut value = || {
            args.next()
                .filter(|s| !s.is_empty() && !s.starts_with("--"))
                .ok_or(USAGE)
        };
        match arg {
            "--" => positional = true,
            "--hidden" => hidden = true,
            "--no-ignore" => flags.push(arg.into()),
            "--null" => null = true,
            "--reverse" => reverse = true,
            "--quiet" => quiet = true,
            "--limit" if limit.is_none() => {
                let n = value()?;
                if !n.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(USAGE);
                }
                let Ok(count @ 1..=10_000) = n.parse::<usize>() else {
                    return Err("files --limit expects a number from 1 to 10000");
                };
                limit = Some(count);
            }
            "--sort" if sort.is_none() => {
                sort = Some(match value()? {
                    key @ ("path" | "modified") => key,
                    _ => return Err(USAGE),
                });
            }
            "--max-depth" if depth.is_none() => {
                let n = value()?;
                if !n.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(USAGE);
                }
                depth = Some(n.parse::<u32>().map_err(|_| USAGE)?);
            }
            "--ext" => {
                let ext = value()?;
                if !valid_extension(ext) {
                    return Err("files --ext expects a literal extension such as rs or d.ts");
                }
                let ext = ext.strip_prefix('.').unwrap_or(ext);
                flags.push(format!("--type-add=runanvil:*.{ext}").into());
                filtered = true;
            }
            "--glob" => {
                let glob = value()?;
                if glob.starts_with('!') || glob.contains(['/', '\\', ':']) {
                    return Err(
                        "files --glob matches file names only. Use DIR for roots and --exclude for exclusions",
                    );
                }
                // A positive --glob in ripgrep would override workspace ignore rules.
                flags.push(format!("--type-add=runanvil:{glob}").into());
                filtered = true;
            }
            "--exclude" => {
                let glob = value()?;
                if glob.starts_with('!') {
                    return Err("files --exclude expects a glob without a leading '!'");
                }
                flags.push(format!("--glob=!{glob}").into());
            }
            _ => return Err(USAGE),
        }
    }

    if quiet {
        // A match can end traversal before ripgrep checks the other roots.
        if roots.len() > 1 {
            return Err("files --quiet accepts at most one directory");
        }
        if sort.is_some() || reverse || null || limit.is_some() {
            return Err(
                "files --quiet cannot be combined with --sort, --reverse, --null or --limit",
            );
        }
        flags.push("--quiet".into());
    }
    if limit.is_some() && roots.len() > 1 {
        return Err("files --limit accepts at most one directory");
    }
    // Frame complete paths even when the caller wants newline-delimited output.
    if null || limit.is_some() {
        flags.push("--null".into());
    }
    if filtered {
        flags.push("--type=runanvil".into());
    }
    if hidden {
        flags.extend(["--hidden".into(), "--iglob=!.git".into()]);
    } else if filtered {
        // A matched type can select dotfiles. Keep them opt-in even with --ext.
        flags.push("--glob=!.*".into());
    }
    if let Some(depth) = depth {
        flags.push(format!("--max-depth={depth}").into());
    }
    if reverse {
        flags.push(format!("--sortr={}", sort.unwrap_or("path")).into());
    } else if let Some(sort) = sort {
        flags.push(format!("--sort={sort}").into());
    }
    flags.push("--".into());
    flags.extend(roots);
    Ok(Arguments {
        args: flags,
        limit: limit.map(|n| (n, null)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Arguments, &'static str> {
        arguments(&args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>())
    }

    fn plan(args: &[&str]) -> Result<Vec<OsString>, &'static str> {
        parsed(args).map(|options| options.args)
    }

    #[test]
    fn limited_walk_always_frames_paths_and_keeps_the_requested_delimiter() {
        let default = parsed(&["--limit", "1"]).unwrap();
        assert_eq!(default.limit, Some((1, false)));
        assert_eq!(&default.args[5..], ["--null", "--"]);
        let sorted = parsed(&[
            "--null",
            "src",
            "--limit",
            "10000",
            "--sort",
            "modified",
            "--reverse",
            "--null",
        ])
        .unwrap();
        assert_eq!(sorted.limit, Some((10_000, true)));
        assert_eq!(
            &sorted.args[5..],
            ["--null", "--sortr=modified", "--", "src/"]
        );
        let literal = parsed(&["--null", "--", "--limit"]).unwrap();
        assert_eq!(literal.limit, None);
        assert_eq!(&literal.args[5..], ["--null", "--", "--limit/"]);
    }

    #[test]
    fn reject_invalid_limits_and_incompatible_walks() {
        for args in [
            &["--limit"][..],
            &["--limit", "0"],
            &["--limit", "+1"],
            &["--limit", "-1"],
            &["--limit", "1.5"],
            &["--limit", "10001"],
            &["--limit", "18446744073709551616"],
            &["--limit", "5", "--limit", "1"],
            &["src", "--limit", "2", "--", "tests"],
            &["--quiet", "--limit", "2"],
            &["--limit", "2", "--quiet"],
        ] {
            assert!(plan(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn default_walk_preserves_parallelism_and_skips_config() {
        assert_eq!(
            plan(&[]).unwrap(),
            [
                "--no-config",
                "--files",
                "--no-require-git",
                "--no-ignore-global",
                "--path-separator=/",
                "--"
            ]
        );
    }

    #[test]
    fn quiet_walk_uses_the_same_scope_and_filters() {
        assert_eq!(&plan(&["--quiet"]).unwrap()[5..], ["--quiet", "--"]);
        let flags = plan(&["--ext", "rs", "src", "--quiet", "--max-depth", "2"]).unwrap();
        assert_eq!(
            &flags[5..],
            [
                "--type-add=runanvil:*.rs",
                "--quiet",
                "--type=runanvil",
                "--glob=!.*",
                "--max-depth=2",
                "--",
                "src/"
            ]
        );
        assert_eq!(&plan(&["--", "--quiet"]).unwrap()[5..], ["--", "--quiet/"]);
    }

    #[test]
    fn quiet_walk_rejects_multiple_roots_and_listing_options() {
        for args in [
            &["src", "--quiet", "tests"][..],
            &["--quiet", "--", "src", "tests"],
            &["--quiet", "--null"],
            &["--null", "--quiet"],
            &["--quiet", "--sort", "modified"],
            &["--sort", "path", "--quiet"],
            &["--reverse", "--quiet"],
            &["-q"],
        ] {
            assert!(plan(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn include_patterns_do_not_override_ignore_files() {
        let flags = plan(&[
            "--ext",
            ".rs",
            "--ext",
            "d.ts",
            "--glob",
            "Make*",
            "--exclude",
            "build/**",
        ])
        .unwrap();
        assert_eq!(
            &flags[5..],
            [
                "--type-add=runanvil:*.rs",
                "--type-add=runanvil:*.d.ts",
                "--type-add=runanvil:Make*",
                "--glob=!build/**",
                "--type=runanvil",
                "--glob=!.*",
                "--"
            ]
        );
    }

    #[test]
    fn roots_are_directories_never_ripgrep_options() {
        let flags = plan(&[
            "src",
            "--max-depth",
            "2",
            "--sort",
            "path",
            "--",
            "--debug",
            "中文 数据/",
        ])
        .unwrap();
        assert_eq!(
            &flags[5..],
            [
                "--max-depth=2",
                "--sort=path",
                "--",
                "src/",
                "--debug/",
                "中文 数据/"
            ]
        );
    }

    #[test]
    fn hidden_files_ignore_handling_and_reverse_sort_are_independent() {
        let flags = plan(&[
            "--hidden",
            "--no-ignore",
            "--null",
            "--reverse",
            "--sort",
            "modified",
        ])
        .unwrap();
        assert_eq!(
            &flags[5..],
            [
                "--no-ignore",
                "--null",
                "--hidden",
                "--iglob=!.git",
                "--sortr=modified",
                "--"
            ]
        );
        assert!(
            plan(&["--reverse"])
                .unwrap()
                .contains(&OsString::from("--sortr=path"))
        );
        assert!(
            plan(&["--no-ignore", "--ext", "rs"])
                .unwrap()
                .contains(&OsString::from("--glob=!.*"))
        );
    }

    #[test]
    fn reject_non_workspace_paths_on_all_platforms() {
        for path in [
            "",
            "-",
            "/",
            "../src",
            "a/../b",
            r"..\lib",
            r"C:\repo",
            "C:src",
            r"\\server\share",
            "src/.git/objects",
        ] {
            assert!(plan(&["--", path]).is_err(), "{path:?}");
        }
    }

    #[test]
    fn reject_unsupported_options_and_ambiguous_values() {
        for args in [
            &["--pre", "tool"][..],
            &["--follow"],
            &["--glob"],
            &["--glob", "src/*.rs"],
            &["--glob", "!*.js"],
            &["--glob", "include:rust"],
            &["--exclude", "!foo"],
            &["--ext", "*.rs"],
            &["--ext", "..rs"],
            &["--ext", "--hidden"],
            &["--max-depth", "4294967296"],
            &["--max-depth", "-1"],
            &["--max-depth", "2", "--max-depth", "3"],
            &["--sort", "unknown"],
            &["--sort", "path", "--sort", "modified"],
        ] {
            assert!(plan(args).is_err(), "{args:?}");
        }
    }
}
