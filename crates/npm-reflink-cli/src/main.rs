use clap::Parser;

/// Rust-powered global Package Store for npm.
#[derive(Debug, Parser)]
#[command(name = "npm-reflink", version, about)]
struct Cli {}

fn main() {
    let _cli = Cli::parse();
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::Cli;

    #[test]
    fn cli_command_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn cli_parses_no_args() {
        let parsed = Cli::try_parse_from(["npm-reflink"]);
        assert!(parsed.is_ok());
    }
}
