//! Output that never panics.
//!
//! Rust ignores `SIGPIPE`, so writing to a pipe whose reader has gone away (`npm-reflink plan |
//! head -1`) fails with `BrokenPipe`, and `print!` or `eprint!` panic on that error. Every
//! command writes its output with [`print_out`] and its diagnostics with [`errln!`] instead.
//!
//! `SIGPIPE` stays ignored: the `worker` and `fast-path --git-session` protocols rely on getting
//! `BrokenPipe` back, so they can drop staging directories and release Store Locks instead of
//! being killed in the middle of a write.

use std::{
    fmt,
    io::{self, Write},
    process::ExitCode,
};

/// Writes a diagnostic line to stderr like `eprintln!`, but ignores write errors.
macro_rules! errln {
    ($($arg:tt)*) => {
        $crate::stdio::write_err(format_args!("{}\n", format_args!($($arg)*)))
    };
}
pub(crate) use errln;

/// Writes `args` to stderr and ignores any error: there is nowhere left to report it.
pub fn write_err(args: fmt::Arguments<'_>) {
    write_line_to(&mut io::stderr().lock(), args);
}

/// Formats `args` in memory and writes them with one `write_all`.
///
/// `io::Stderr` is unbuffered, so `write_fmt` would issue one `write(2)` per format piece. The
/// worker shares stderr with npm under `NPM_REFLINK_DEBUG`, and npm's lines would land in the
/// middle of ours. A single write of at most `PIPE_BUF` bytes reaches a pipe in one piece.
fn write_line_to(out: &mut impl Write, args: fmt::Arguments<'_>) {
    let _ = out.write_all(fmt::format(args).as_bytes());
}

/// Writes a command's output to stdout and returns the command's exit code.
///
/// A reader that stops reading early (`BrokenPipe`) is not an error and `code` stands. Any other
/// write error is reported on stderr and the command fails.
pub fn print_out(text: &str, code: ExitCode) -> ExitCode {
    write_out(&mut io::stdout().lock(), text, code)
}

fn write_out(out: &mut impl Write, text: &str, code: ExitCode) -> ExitCode {
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Ok(()) => code,
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => code,
        Err(err) => {
            errln!("npm-reflink: cannot write to stdout: {err}");
            ExitCode::FAILURE
        }
    }
}
