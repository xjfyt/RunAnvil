//! Single-file runtime child entry points, separate from the public CLI.
use std::io::Write;

pub fn dispatch() -> Option<std::process::ExitCode> {
    let mut args = std::env::args_os().skip(1);
    let command = args.next()?;
    match command.to_str() {
        Some("--licenses") if args.next().is_none() => {
            let bytes = miniz_oxide::inflate::decompress_to_vec_with_limit(
                include_bytes!("../notices.deflate"),
                16 * 1024 * 1024,
            )
            .expect("invalid linked notices");
            if std::io::stdout().lock().write_all(&bytes).is_err() {
                std::process::exit(1);
            }
            std::process::exit(0);
        }
        Some("__rg") => Some(ripgrep::main()),
        #[cfg(windows)]
        Some("__fastsh" | "__fastsh_host") => {
            let args: Vec<_> = args.collect();
            if let [run, quiet, sep, cmd] = args.as_slice()
                && run == "run"
                && quiet == "--quiet"
                && sep == "--"
                && let Some(cmd) = cmd.to_str()
            {
                if let Err(error) = fastsh::run(cmd.to_owned(), command == "__fastsh_host") {
                    eprintln!("fastsh: {error:#}");
                    std::process::exit(1);
                }
            }
            std::process::exit(125);
        }
        #[cfg(unix)]
        Some("__fd") => {
            fd_find::main();
            std::process::exit(0);
        }
        #[cfg(unix)]
        Some("__jq") => run_jq(args),
        _ => None,
    }
}

#[cfg(unix)]
fn run_jq(args: impl Iterator<Item = std::ffi::OsString>) -> ! {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStringExt;

    unsafe extern "C" {
        fn runanvil_jq(argc: libc::c_int, argv: *mut *mut libc::c_char) -> libc::c_int;
    }
    let mut storage: Vec<_> = std::iter::once("jq".into())
        .chain(args)
        .map(|arg| {
            CString::new(arg.into_vec())
                .expect("OS argv")
                .into_bytes_with_nul()
        })
        .collect();
    let argc = storage.len() as libc::c_int;
    let mut argv: Vec<_> = storage
        .iter_mut()
        .map(|arg| arg.as_mut_ptr().cast())
        .collect();
    argv.push(std::ptr::null_mut());
    // SAFETY: This runs only in a fresh worker and passes a writable, NUL-terminated
    // argv array with a final null pointer. All buffers live until process exit.
    let code = unsafe { runanvil_jq(argc, argv.as_mut_ptr()) };
    std::process::exit(code);
}
