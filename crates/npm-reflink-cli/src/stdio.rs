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
    let _ = io::stderr().lock().write_fmt(args);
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

#[cfg(test)]
mod tests {
    use std::{
        io::{self, Write},
        process::ExitCode,
    };

    use super::write_out;

    /// A writer that fails every write with `kind`.
    struct Failing(io::ErrorKind);

    impl Write for Failing {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::from(self.0))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writes_text_and_keeps_code() {
        let mut out = Vec::new();
        assert_eq!(
            write_out(&mut out, "hi\n", ExitCode::FAILURE),
            ExitCode::FAILURE
        );
        assert_eq!(out, b"hi\n");
        assert_eq!(
            write_out(&mut out, "", ExitCode::SUCCESS),
            ExitCode::SUCCESS
        );
    }

    #[test]
    fn broken_pipe_keeps_code() {
        let mut out = Failing(io::ErrorKind::BrokenPipe);
        assert_eq!(
            write_out(&mut out, "x", ExitCode::SUCCESS),
            ExitCode::SUCCESS
        );
        assert_eq!(
            write_out(&mut out, "x", ExitCode::FAILURE),
            ExitCode::FAILURE
        );
    }

    #[test]
    fn other_write_errors_fail() {
        for kind in [io::ErrorKind::StorageFull, io::ErrorKind::PermissionDenied] {
            let mut out = Failing(kind);
            assert_eq!(
                write_out(&mut out, "x", ExitCode::SUCCESS),
                ExitCode::FAILURE
            );
        }
    }

    #[test]
    fn flush_errors_count() {
        struct FailingFlush;
        impl Write for FailingFlush {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::from(io::ErrorKind::StorageFull))
            }
        }
        assert_eq!(
            write_out(&mut FailingFlush, "x", ExitCode::SUCCESS),
            ExitCode::FAILURE
        );
    }
}
