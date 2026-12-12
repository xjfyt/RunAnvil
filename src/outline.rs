//! Bounded, line-oriented source navigation for the supervised worker.
//! A lexical pass removes comments and literal bodies before matching declarations.

use crate::text_tools::{MAX_INPUT, append, scan};
use std::io::{self, Write};
use std::path::Path;

const USAGE: &str = "outline --symbols [--contains TEXT] [--limit N] [--] FILE";
const MAX_SIGNATURE: usize = 200;

pub fn run(args: &[String]) -> Result<(), String> {
    let root = std::env::current_dir().map_err(|e| format!("outline: {e}"))?;
    let output = render(&root, args).map_err(|e| format!("outline: {e}"))?;
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(output.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|e| format!("outline: {e}"))
}

fn render(root: &Path, args: &[String]) -> Result<String, String> {
    let mut args = args.iter().map(String::as_str);
    let mut contains = "";
    let mut limit = 200;
    let name = loop {
        match args.next().ok_or(USAGE)? {
            "-h" | "--help" => return Ok(format!("usage: {USAGE}\n")),
            "--contains" => contains = args.next().filter(|s| !s.is_empty()).ok_or(USAGE)?,
            "--limit" => {
                limit = args
                    .next()
                    .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                    .and_then(|s| s.parse::<usize>().ok())
                    .filter(|n| (1..=1000).contains(n))
                    .ok_or("expected --limit 1..1000")?;
            }
            "--" => break args.next().ok_or(USAGE)?,
            arg if arg.starts_with('-') => return Err(USAGE.into()),
            file => break file,
        }
    };
    if args.next().is_some() {
        return Err(USAGE.into());
    }
    let lang =
        Language::for_file(name).ok_or_else(|| format!("{name}: unsupported file extension"))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut budget = MAX_INPUT;
    let mut output = String::new();
    let mut lexer = Lexer::default();
    let mut code = String::new();
    let mut emitted = 0;
    let mut truncated = false;
    scan(&root, name, &mut budget, 1, |index, line| {
        if truncated {
            return Ok(());
        }
        let line = if index == 1 {
            line.trim_start_matches('\u{feff}')
        } else {
            line
        };
        lexer.mask(lang, line, &mut code);
        let Some(signature) = signature(lang, code.trim()) else {
            return Ok(());
        };
        if !signature.contains(contains) {
            return Ok(());
        }
        if emitted == limit {
            truncated = true;
            return append(
                &mut output,
                &format!("... [truncated at {limit} outline lines]\n"),
            );
        }
        emitted += 1;
        append(&mut output, &format!("{name}:{index}: {signature}\n"))
    })?;
    Ok(output)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Language {
    Rust,
    Script,
    Python,
    Go,
}

impl Language {
    fn for_file(name: &str) -> Option<Self> {
        match Path::new(name)
            .extension()?
            .to_str()?
            .to_ascii_lowercase()
            .as_str()
        {
            "rs" => Some(Self::Rust),
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Some(Self::Script),
            "py" | "pyi" => Some(Self::Python),
            "go" => Some(Self::Go),
            _ => None,
        }
    }
}

// Only ASCII delimiters move the start of a UTF-8 span. Keep a single marker
// for a literal so its contents cannot introduce a declaration or end a header.
#[derive(Clone, Copy, Default)]
enum Lexer {
    #[default]
    Code,
    Comment(usize),
    String {
        quote: u8,
        triple: bool,
    },
    RustRaw(usize),
}

impl Lexer {
    fn mask(&mut self, lang: Language, line: &str, out: &mut String) {
        out.clear();
        let bytes = line.as_bytes();
        let mut start = 0;
        let mut i = 0;
        while i < bytes.len() {
            let rest = &bytes[i..];
            let ch = rest[0];
            match *self {
                Self::Code => {
                    if (lang == Language::Python && ch == b'#')
                        || (lang != Language::Python && rest.starts_with(b"//"))
                    {
                        out.push_str(&line[start..i]);
                        return;
                    }
                    if lang != Language::Python && rest.starts_with(b"/*") {
                        out.push_str(&line[start..i]);
                        out.push(' ');
                        *self = Self::Comment(1);
                        i += 2;
                        continue;
                    }
                    let quoted = match ch {
                        b'"' => true,
                        b'\'' if lang == Language::Rust => {
                            // A lifetime or loop label must not swallow the rest of the line.
                            let tail = &line[i + 1..];
                            tail.starts_with('\\') || tail.chars().nth(1) == Some('\'')
                        }
                        b'\'' => true,
                        b'`' => matches!(lang, Language::Go | Language::Script),
                        _ => false,
                    };
                    if !quoted {
                        i += 1;
                        continue;
                    }
                    out.push_str(&line[start..i]);
                    out.push('…');
                    let triple = lang == Language::Python && rest.starts_with(&[ch; 3]);
                    *self = if lang == Language::Rust
                        && ch == b'"'
                        && let Some(hashes) = rust_raw_hashes(&bytes[..i])
                    {
                        Self::RustRaw(hashes)
                    } else {
                        Self::String { quote: ch, triple }
                    };
                    i += if triple { 3 } else { 1 };
                }
                Self::Comment(depth) => {
                    if lang == Language::Rust && rest.starts_with(b"/*") {
                        *self = Self::Comment(depth + 1);
                        i += 2;
                    } else if rest.starts_with(b"*/") {
                        i += 2;
                        if depth == 1 {
                            *self = Self::Code;
                            start = i;
                        } else {
                            *self = Self::Comment(depth - 1);
                        }
                    } else {
                        i += 1;
                    }
                }
                Self::RustRaw(hashes) => {
                    i += 1;
                    if ch == b'"' && rest[1..].iter().take_while(|&&b| b == b'#').count() >= hashes
                    {
                        i += hashes;
                        *self = Self::Code;
                        start = i;
                    }
                }
                Self::String { quote, triple } => {
                    if ch == b'\\' && !(lang == Language::Go && quote == b'`') {
                        if rest.len() == 1 {
                            return; // escaped physical newline
                        }
                        i += 2;
                    } else if ch == quote && (!triple || rest.starts_with(&[quote; 3])) {
                        i += if triple { 3 } else { 1 };
                        *self = Self::Code;
                        start = i;
                    } else {
                        i += 1;
                    }
                }
            }
        }
        match *self {
            Self::Code => out.push_str(&line[start..]),
            Self::String {
                quote,
                triple: false,
            } if quote != b'`' && lang != Language::Rust => {
                *self = Self::Code;
            }
            _ => {}
        }
    }
}

fn rust_raw_hashes(prefix: &[u8]) -> Option<usize> {
    let hashes = prefix.iter().rev().take_while(|&&b| b == b'#').count();
    prefix[..prefix.len() - hashes]
        .ends_with(b"r")
        .then_some(hashes)
}

fn word(line: &str) -> (&str, &str) {
    let n = line
        .find(|c: char| !c.is_alphanumeric() && !matches!(c, '_' | '$'))
        .unwrap_or(line.len());
    (&line[..n], line[n..].trim_start())
}

fn named(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || matches!(c, '_' | '$'))
}

fn skip_modifiers<'a>(mut s: &'a str, modifiers: &[&str]) -> &'a str {
    loop {
        let (token, rest) = word(s);
        if !modifiers.contains(&token) || rest.starts_with('(') {
            return s;
        }
        s = rest;
    }
}

fn rust_declaration(mut line: &str) -> Option<&str> {
    // Short functions and tuple structs often share a line with an attribute.
    while let Some(attr) = line.strip_prefix("#[") {
        let mut depth = 1;
        let end = attr.find(|ch| {
            match ch {
                '[' => depth += 1,
                ']' => depth -= 1,
                _ => {}
            }
            depth == 0
        })?;
        line = attr[end + 1..].trim_start();
    }
    let mut s = line;
    if let ("pub", rest) = word(s) {
        s = if let Some(scope) = rest.strip_prefix('(') {
            scope.split_once(')')?.1.trim_start()
        } else {
            rest
        };
    }
    s = skip_modifiers(s, &["default", "async", "unsafe"]);
    if let ("const", rest) = word(s)
        && matches!(word(rest).0, "fn" | "unsafe" | "extern")
    {
        s = skip_modifiers(rest, &["unsafe"]);
    }
    if let ("extern", rest) = word(s) {
        s = rest.trim_start_matches('…').trim_start();
    }
    let (kind, tail) = word(s);
    match kind {
        "fn" | "struct" | "enum" | "union" | "trait" | "mod" | "type" if named(tail) => Some(line),
        "impl" if named(tail) || tail.starts_with('<') => Some(line),
        "macro_rules"
            if tail
                .strip_prefix('!')
                .is_some_and(|s| named(s.trim_start())) =>
        {
            Some(line)
        }
        "const" | "static" if named(tail) => Some(line.split('=').next()?),
        _ => None,
    }
}

fn script_declaration(line: &str) -> Option<&str> {
    let exported = word(line).0 == "export";
    let s = skip_modifiers(
        line,
        &[
            "export",
            "default",
            "declare",
            "abstract",
            "async",
            "public",
            "private",
            "protected",
            "static",
            "override",
            "get",
            "set",
        ],
    );
    let (kind, tail) = word(s);
    match kind {
        "function" if named(tail.trim_start_matches('*').trim_start()) => Some(line),
        "class" | "interface" | "enum" | "type" | "namespace" if named(tail) => Some(line),
        "const" if word(tail).0 == "enum" => Some(line),
        "const" | "let" | "var" if named(tail) => {
            let (binding, value) = line.split_once('=').unwrap_or((line, ""));
            let value = skip_modifiers(value.trim_start(), &["async"]);
            if word(value).0 == "function" {
                return Some(line);
            }
            // Ignore arrows inside a callback argument or an object literal.
            let arrow = header(line, Language::Script, true);
            if arrow.ends_with("=>") {
                return Some(arrow);
            }
            exported.then_some(binding)
        }
        "if" | "for" | "while" | "catch" | "switch" | "with" | "return" | "function" => None,
        _ if named(kind) && tail.starts_with(['(', '<']) => {
            let head = header(line, Language::Script, false);
            (head.contains(')') && line[head.len()..].starts_with('{')).then_some(head)
        }
        _ => None,
    }
}

// A body delimiter inside a parameter list (destructuring, dict defaults,
// array lengths) belongs to the signature. Never collect subsequent lines.
fn header(line: &str, lang: Language, arrow: bool) -> &str {
    let mut depth = 0usize;
    for (i, ch) in line.char_indices() {
        match ch {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            ':' if lang == Language::Python => return &line[..=i],
            '{' | ';' => return &line[..i],
            '=' if arrow && line[i..].starts_with("=>") => return &line[..i + 2],
            _ => {}
        }
    }
    // A line ending in a nested arrow (map(x =>) is not itself an arrow declaration.
    if arrow { "" } else { line }
}

fn signature(lang: Language, line: &str) -> Option<String> {
    if line.is_empty() {
        return None;
    }
    let declaration = match lang {
        Language::Rust => rust_declaration(line)?,
        Language::Script => script_declaration(line)?,
        Language::Python => {
            let (kind, tail) = word(skip_modifiers(line, &["async"]));
            (matches!(kind, "class" | "def") && named(tail)).then_some(line)?
        }
        Language::Go => {
            let (kind, mut tail) = word(line);
            if kind == "func" && tail.starts_with('(') {
                tail = tail.split_once(')')?.1.trim_start();
                if !word(tail).1.starts_with('(') {
                    return None;
                }
            }
            (matches!(kind, "func" | "type") && named(tail)).then_some(line)?
        }
    };
    let head = header(declaration, lang, false).trim_end();
    let mut result: String = head
        .chars()
        .take(MAX_SIGNATURE + 1)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if result.len() > MAX_SIGNATURE {
        result.truncate(result.floor_char_boundary(MAX_SIGNATURE - '…'.len_utf8()));
        result.push('…');
    }
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "runanvil-outline-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str, text: impl AsRef<[u8]>) {
            fs::write(self.0.join(name), text).unwrap();
        }

        fn call(&self, args: &[&str]) -> Result<String, String> {
            render(
                &self.0,
                &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            )
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    #[test]
    fn rust_keeps_visibility_lifetimes_and_line_numbers() {
        let f = Fixture::new();
        f.file(
            "lib.rs",
            concat!(
                "\u{feff}pub(crate) mod api;\r\n",
                "pub use api::run;\n",
                "/* nested /* comment */\nfn hidden() {}\n*/ pub trait Reader {\n",
                "    fn read<'a>(&'a self) -> &'a str;\n}\n",
                "pub const EXAMPLE: &str = r##\" quote \"#\nfn fake() {}\n\"##;\n",
                "let c = '中'; // fn nope()\n",
                "impl<T> Reader for Service<T> {\n",
                "    pub(super) async unsafe fn run() { call(); }\n}\n",
                "unsafe extern \"C\" fn entry() { init(); }\n",
                "macro_rules! build { () => { } }\n",
                "pub const fn id(x: u32) -> u32 { x }",
            ),
        );
        assert_eq!(
            f.call(&["lib.rs"]).unwrap(),
            concat!(
                "lib.rs:1: pub(crate) mod api\n",
                "lib.rs:5: pub trait Reader\n",
                "lib.rs:6: fn read<'a>(&'a self) -> &'a str\n",
                "lib.rs:8: pub const EXAMPLE: &str\n",
                "lib.rs:12: impl<T> Reader for Service<T>\n",
                "lib.rs:13: pub(super) async unsafe fn run()\n",
                "lib.rs:15: unsafe extern … fn entry()\n",
                "lib.rs:16: macro_rules! build\n",
                "lib.rs:17: pub const fn id(x: u32) -> u32\n",
            )
        );
    }

    #[test]
    fn typescript_hides_template_literals_comments_and_callback_bodies() {
        let f = Fixture::new();
        f.file(
            "ui.tsx",
            concat!(
                "/*\nexport type Fake = number\n*/\n",
                "const example = `escaped \\`\nfunction fake() {}\n`;\n",
                "export interface Item { value: string }\n",
                "export default abstract class View {\n",
                "  public async load({ id }: Item) { if (id) { return 'ok'; } }\n",
                "  if (ready) { run(); }\n}\n",
                "const f = ({x}, y = '/*') => x + y;\n",
                "const callback = items.map(x => x + 1);\n",
                "export const version = '1.0';\n",
                "export async function run() { return 42; }",
            ),
        );
        assert_eq!(
            f.call(&["ui.tsx"]).unwrap(),
            concat!(
                "ui.tsx:7: export interface Item\n",
                "ui.tsx:8: export default abstract class View\n",
                "ui.tsx:9: public async load({ id }: Item)\n",
                "ui.tsx:12: const f = ({x}, y = …) =>\n",
                "ui.tsx:14: export const version\n",
                "ui.tsx:15: export async function run()\n",
            )
        );
        for ext in ["ts", "mts", "cts", "js", "jsx", "cjs", "mjs"] {
            let name = format!("sample.{ext}");
            f.file(&name, "function* events() { yield 1; }\n");
            assert_eq!(
                f.call(&[&name]).unwrap(),
                format!("{name}:1: function* events()\n")
            );
        }
    }

    #[test]
    fn python_ignores_docstrings_and_keeps_annotated_parameters() {
        let f = Fixture::new();
        f.file(
            "中文 数据.py",
            concat!(
                "r\"\"\"sample\nclass Fake:\n\"\"\"\n",
                "class Parser:\n",
                "    '''example\ndef not_real():\n'''\n",
                "    # def ignore():\n",
                "    async def 读取(self, url: str = '#') -> str: return url\n",
                "def multiline(\n    value: int,\n): pass\n"
            ),
        );
        assert_eq!(
            f.call(&["中文 数据.py"]).unwrap(),
            concat!(
                "中文 数据.py:4: class Parser:\n",
                "中文 数据.py:9: async def 读取(self, url: str = …) -> str:\n",
                "中文 数据.py:10: def multiline(\n",
            )
        );
    }

    #[test]
    fn go_hides_raw_strings_and_recognizes_receivers() {
        let f = Fixture::new();
        f.file(
            "code.go",
            concat!(
                "package demo\nconst text = `abc\\\nfunc fake() {}\n`\n",
                "type Queue[T any] struct { d []T }\n",
                "func (q *Queue[T]) Pop() (T, bool) { panic(0) }\n",
                "func main() { go run() }\nfunc() { }\n"
            ),
        );
        assert_eq!(
            f.call(&["code.go"]).unwrap(),
            concat!(
                "code.go:5: type Queue[T any] struct\n",
                "code.go:6: func (q *Queue[T]) Pop() (T, bool)\n",
                "code.go:7: func main()\n",
            )
        );
    }

    #[test]
    fn short_attributes_and_method_names_are_not_confused_with_modifiers() {
        let f = Fixture::new();
        f.file(
            "types.rs",
            "#[derive(Debug)] pub struct Id(u32);\n#[inline] pub fn value() -> u32 { 0 }",
        );
        assert_eq!(
            f.call(&["types.rs"]).unwrap(),
            "types.rs:1: pub struct Id(u32)\ntypes.rs:2: pub fn value() -> u32\n"
        );
        f.file(
            "map.ts",
            "class Store {\nget() { return 1; }\n}\nconst result = list.map(x =>\nx);",
        );
        assert_eq!(
            f.call(&["map.ts"]).unwrap(),
            "map.ts:1: class Store\nmap.ts:2: get()\n"
        );
    }

    #[test]
    fn literal_filter_precedes_limit_and_exact_limit_has_no_warning() {
        let f = Fixture::new();
        f.file(
            "-f.pyi",
            "def stop(): ...\ndef run(): ...\ndef rerun(): ...\n",
        );
        assert_eq!(
            f.call(&["--limit", "1", "--contains", "run()", "--", "-f.pyi"])
                .unwrap(),
            "-f.pyi:2: def run():\n... [truncated at 1 outline lines]\n"
        );
        assert_eq!(
            f.call(&["--limit", "1", "--contains", "def run()", "--", "-f.pyi"])
                .unwrap(),
            "-f.pyi:2: def run():\n"
        );
        assert!(
            f.call(&["--contains", "RUN.*", "--", "-f.pyi"])
                .unwrap()
                .is_empty()
        );
        f.file(
            "long.rs",
            format!("fn {}() {{}}\n", "名字".repeat(80)).repeat(201),
        );
        let out = f.call(&["long.rs"]).unwrap();
        assert_eq!(out.lines().count(), 201);
        assert!(out.ends_with("... [truncated at 200 outline lines]\n"));
        for line in out.lines().take(200) {
            let (_, signature) = line.split_once(": ").unwrap();
            assert!(signature.len() <= MAX_SIGNATURE && signature.ends_with('…'));
        }
    }

    #[test]
    fn invalid_operands_and_unselected_bad_input_never_produce_partial_results() {
        let f = Fixture::new();
        f.file("ok.rs", "fn ok() {}");
        f.file("file.txt", "fn rejected() {}");
        for args in [
            &[][..],
            &["--limit", "0", "ok.rs"],
            &["--limit", "+1", "ok.rs"],
            &["--limit", "1001", "ok.rs"],
            &["--contains", "", "ok.rs"],
            &["--match", "fn", "ok.rs"],
            &["ok.rs", "ok.rs"],
            &["file.txt"],
            &["../ok.rs"],
            &["missing.rs"],
            &["."],
        ] {
            assert!(f.call(args).is_err(), "{args:?}");
        }
        let args = ["--limit", "1", "bad.rs"];
        for bad in [0, 0xff] {
            let mut data = b"fn first() {}\nfn extra() {}\n".to_vec();
            data.push(bad);
            f.file("bad.rs", data);
            assert!(f.call(&args).unwrap_err().contains("UTF-8"));
        }
        f.file(
            "bad.rs",
            format!("fn ok() {{}}\n{}\n", "a".repeat(256 * 1024)),
        );
        assert!(f.call(&args).unwrap_err().contains("256 KiB"));
        let mut file = fs::File::create(f.0.join("bad.rs")).unwrap();
        file.write_all(b"fn first() {}\nfn extra() {}\n").unwrap();
        let line = "a".repeat(64 * 1024 - 1) + "\n";
        for _ in 0..MAX_INPUT / line.len() {
            file.write_all(line.as_bytes()).unwrap();
        }
        drop(file);
        assert!(f.call(&args).unwrap_err().contains("16 MiB"));
    }
}
