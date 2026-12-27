mod docs;

use std::{
    env,
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::{Component, Path, PathBuf},
    process::ExitCode,
};

use npm_reflink_lint::{
    LintError,
    lex::{self, Lang},
    lint, strip,
};

const USAGE: &str = "usage:
  cargo repo-lint [--report-only] [PATH...]   lint crates/ or the given paths
  cargo repo-lint docs [--advice] [PATH...]   check Markdown prose
  cargo repo-lint strip PATH...               remove banned comments, checking token equivalence
  cargo repo-lint tokens-equal A B            compare the non-comment tokens of two files
";

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(error) => {
            stderr(&format!("repo-lint: {error}\n"));
            ExitCode::from(2)
        }
    }
}

fn stdout(text: &str) {
    let _ = io::stdout().lock().write_all(text.as_bytes());
}

fn stderr(text: &str) {
    let _ = io::stderr().lock().write_all(text.as_bytes());
}

fn run(args: &[String]) -> Result<ExitCode, LintError> {
    let cwd = env::current_dir().map_err(LintError::io(Path::new(".")))?;
    match args.split_first() {
        Some((command, rest)) if command == "docs" => docs::run(&workspace_root(&cwd)?, rest),
        Some((command, rest)) if command == "strip" => strip_command(&cwd, rest),
        Some((command, rest)) if command == "tokens-equal" => tokens_equal(&cwd, rest),
        Some((command, _)) if command == "-h" || command == "--help" => {
            stdout(USAGE);
            Ok(ExitCode::SUCCESS)
        }
        _ => lint_command(&cwd, args),
    }
}

fn absolute(cwd: &Path, arg: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in cwd.join(arg).components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

fn workspace_root(cwd: &Path) -> Result<PathBuf, LintError> {
    cwd.ancestors()
        .find(|dir| {
            fs::read_to_string(dir.join("Cargo.toml"))
                .is_ok_and(|text| text.lines().any(|l| l.trim() == "[workspace]"))
        })
        .map(Path::to_path_buf)
        .ok_or_else(|| LintError::Usage("no Cargo workspace above the current directory".into()))
}

fn lint_command(cwd: &Path, args: &[String]) -> Result<ExitCode, LintError> {
    let mut report_only = false;
    let mut scope = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--report-only" => report_only = true,
            flag if flag.starts_with('-') => {
                return Err(LintError::Usage(format!("unknown flag `{flag}`\n{USAGE}")));
            }
            path => scope.push(absolute(cwd, path)),
        }
    }
    let root = workspace_root(cwd)?;
    let report = lint(&root, &scope)?;
    let mut out = String::new();
    for violation in &report.violations {
        let _ = writeln!(out, "{violation}");
    }
    stdout(&out);
    let mut err = String::new();
    for error in &report.errors {
        let _ = writeln!(err, "{error}");
    }
    let mode = if report_only { " [report only]" } else { "" };
    let _ = writeln!(err, "{}{mode}", report.summary());
    stderr(&err);
    Ok(if !report.errors.is_empty() {
        ExitCode::from(2)
    } else if report.violations.is_empty() || report_only {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn strip_command(cwd: &Path, args: &[String]) -> Result<ExitCode, LintError> {
    if args.is_empty() {
        return Err(LintError::Usage(format!(
            "strip needs at least one path\n{USAGE}"
        )));
    }
    let paths: Vec<PathBuf> = args.iter().map(|a| absolute(cwd, a)).collect();
    let root = workspace_root(cwd).ok();
    let summary = strip::strip_paths(root.as_deref(), &paths)?;
    let mut out = String::new();
    for path in &summary.stripped {
        let _ = writeln!(out, "stripped {path}");
    }
    stdout(&out);
    let mut err = String::new();
    for failure in &summary.failed {
        let _ = writeln!(err, "refused {failure}");
    }
    let _ = writeln!(
        err,
        "repo-lint strip: {} stripped, {} unchanged, {} refused; node --check passed on {} files",
        summary.stripped.len(),
        summary.unchanged,
        summary.failed.len(),
        summary.node_checked
    );
    if summary.node_missing {
        let _ = writeln!(err, "node is not on PATH; JavaScript was not checked");
    }
    stderr(&err);
    Ok(if summary.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

fn tokens_equal(cwd: &Path, args: &[String]) -> Result<ExitCode, LintError> {
    let [left, right] = args else {
        return Err(LintError::Usage(format!(
            "tokens-equal needs two paths\n{USAGE}"
        )));
    };
    let load = |arg: &String| -> Result<(String, Vec<lex::Token>), LintError> {
        let path = absolute(cwd, arg);
        let lang = Lang::of(&path)
            .ok_or_else(|| LintError::Usage(format!("{arg}: not a .rs, .cjs or .js file")))?;
        let src = fs::read_to_string(&path).map_err(LintError::io(&path))?;
        let tokens = lex::lex(lang, &src).map_err(|error| LintError::Lex {
            path: path.clone(),
            error,
        })?;
        Ok((src, tokens))
    };
    let (a, a_tokens) = load(left)?;
    let (b, b_tokens) = load(right)?;
    match lex::first_divergence(&a, &a_tokens, &b, &b_tokens) {
        None => {
            let count = lex::significant(&a_tokens);
            stdout(&format!("tokens equal: {count} non-comment tokens\n"));
            Ok(ExitCode::SUCCESS)
        }
        Some(divergence) => {
            stdout(&format!(
                "tokens differ ({left} vs {right}): {divergence}\n"
            ));
            Ok(ExitCode::from(1))
        }
    }
}
