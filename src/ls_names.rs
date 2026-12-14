//! Opt-in, single-directory listing for hosts that capture plain UTF-8 lines.
use std::fs;
use std::io::{self, Write};
use std::os::windows::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_REPARSE_POINT,
};

const LIMIT: usize = 1024;
const USAGE: &str = "expected [-1aA] [--] [DIRECTORY]";

#[derive(PartialEq)]
enum Visibility {
    Visible,
    AlmostAll,
    All,
}

fn arguments(mut args: &[String]) -> io::Result<(Visibility, &str)> {
    let mut mode = Visibility::Visible;
    while let [arg, rest @ ..] = args {
        let Some(flags) = arg.strip_prefix('-') else {
            break;
        };
        args = rest;
        if arg == "--" {
            break;
        }
        if flags.is_empty() {
            return Err(io::Error::other(USAGE));
        }
        for flag in flags.bytes() {
            match flag {
                b'1' => {}
                b'a' => mode = Visibility::All,
                b'A' => mode = Visibility::AlmostAll,
                _ => return Err(io::Error::other(USAGE)),
            }
        }
    }
    match args {
        [] => Ok((mode, ".")),
        [dir] if !dir.is_empty() => Ok((mode, dir)),
        _ => Err(io::Error::other(USAGE)),
    }
}

fn directory(name: &str) -> io::Result<PathBuf> {
    let invalid = || io::Error::other("expected a relative directory without links");
    if name.contains([':', '*', '?']) || name.chars().any(char::is_control) {
        return Err(invalid());
    }
    let root = std::env::current_dir()?.canonicalize()?;
    let mut path = root.clone();
    for part in Path::new(name).components() {
        match part {
            Component::CurDir => continue,
            Component::Normal(part) => path.push(part),
            _ => return Err(invalid()),
        }
        let meta = path.symlink_metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(invalid());
        }
    }
    if !path.canonicalize()?.starts_with(&root) {
        return Err(invalid());
    }
    Ok(path)
}

pub fn run(args: &[String]) -> io::Result<()> {
    let (mode, dir) = arguments(args)?;
    let mut names = Vec::new();
    if mode == Visibility::All {
        names.extend([".".to_owned(), "..".to_owned()]);
    }
    for (index, entry) in fs::read_dir(directory(dir)?)?.enumerate() {
        if index == LIMIT {
            return Err(io::Error::other("directory exceeds 1024 entries"));
        }
        let entry = entry?;
        // On Windows a leading dot alone does not mark a file as hidden.
        let attr = entry.metadata()?.file_attributes();
        if attr & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::other("directory contains a link"));
        }
        if mode == Visibility::Visible && attr & FILE_ATTRIBUTE_HIDDEN != 0 {
            continue;
        }
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| io::Error::other("invalid Unicode filename"))?;
        if name.chars().any(char::is_control) {
            return Err(io::Error::other("control character in filename"));
        }
        names.push(name);
    }
    names.sort_unstable();
    let mut out = io::BufWriter::new(io::stdout().lock());
    for name in names {
        writeln!(out, "{name}")?;
    }
    out.flush()
}
