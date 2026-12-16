use std::io;

use npm_reflink_core::fast_path::{FastPathResult, GitKeys, GitSession, GitSessionError};

pub(super) struct StdioGitSession<R, W> {
    pub(super) input: R,
    pub(super) output: W,
}

impl<R: io::BufRead, W: io::Write> GitSession for StdioGitSession<R, W> {
    fn exchange(&mut self, answer: &FastPathResult) -> Result<GitKeys, GitSessionError> {
        let json = serde_json::to_string(answer).map_err(io::Error::other)?;
        writeln!(self.output, "{json}")?;
        self.output.flush()?;
        let mut line = String::new();
        if self.input.read_line(&mut line)? == 0 {
            return Err(GitSessionError::Closed);
        }
        serde_json::from_str(&line).map_err(|err| GitSessionError::Invalid(err.to_string()))
    }
}
