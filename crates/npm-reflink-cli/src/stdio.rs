use std::{
    fmt,
    io::{self, Write},
    process::ExitCode,
};

macro_rules! errln {
    ($($arg:tt)*) => {
        $crate::stdio::write_err(format_args!("{}\n", format_args!($($arg)*)))
    };
}
pub(crate) use errln;

pub fn write_err(args: fmt::Arguments<'_>) {
    write_line_to(&mut io::stderr().lock(), args);
}

fn write_line_to(out: &mut impl Write, args: fmt::Arguments<'_>) {
    let _ = out.write_all(fmt::format(args).as_bytes());
}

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
