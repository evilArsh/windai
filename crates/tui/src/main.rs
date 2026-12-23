mod app;
mod backend;
mod logging;
mod terminal;
mod ui;

use backend::Backend;
use logging::Logger;
use std::env;
use std::error::Error;
use std::io::{self, IsTerminal};
use std::num::NonZeroUsize;
use std::process;
use terminal::Exit;
use utils::dirs::AppDirs;

const HELP: &str = "Windai · Terminal chat
Usage: windai [OPTIONS]

  --cache-size N    Cache up to N idle sessions (default 10)
  -h, --help        Show help
  -V, --version     Show version

The current directory is your workspace.
WIND_ROOT_DIR sets the data directory (default ~/.windai).
WIND_TUI_CACHE_SIZE sets the default cache size.";
const VERSION: &str = concat!(env!("CARGO_BIN_NAME"), " ", env!("CARGO_PKG_VERSION"));

#[derive(Debug, PartialEq)]
enum Cli {
    Run(NonZeroUsize),
    Print(&'static str),
}

fn parse_args(
    mut args: impl Iterator<Item = String>,
    default: Option<String>,
) -> Result<Cli, String> {
    let mut size = default.unwrap_or_else(|| "10".into());
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Cli::Print(HELP)),
            "-V" | "--version" => return Ok(Cli::Print(VERSION)),
            "--cache-size" => size = args.next().ok_or("--cache-size requires a value")?,
            _ => return Err(format!("Unknown option {arg}")),
        }
    }
    size.parse()
        .map(Cli::Run)
        .map_err(|_| "Cache size must be a positive integer".to_string())
}

fn main() -> Result<(), Box<dyn Error>> {
    match parse_args(env::args().skip(1), env::var("WIND_TUI_CACHE_SIZE").ok())? {
        Cli::Print(text) => {
            println!("{text}");
            Ok(())
        }
        Cli::Run(limit) => run(limit),
    }
}

#[tokio::main]
async fn run(limit: NonZeroUsize) -> Result<(), Box<dyn Error>> {
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        return Err("An interactive terminal is required".into());
    }
    let logger = Logger::init()?;
    let backend = Backend::open(AppDirs::resolve(), &env::current_dir()?, limit).await?;
    if terminal::run(backend, logger).await? == Exit::Forced {
        process::exit(130);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_limit_precedence_and_validation() {
        let parse = |args: &[&str], env: Option<&str>| {
            parse_args(args.iter().map(ToString::to_string), env.map(String::from))
        };
        let run = |n| Ok(Cli::Run(NonZeroUsize::new(n).unwrap()));
        assert_eq!(parse(&[], None), run(10));
        assert_eq!(parse(&[], Some("3")), run(3));
        assert_eq!(parse(&["--cache-size", "12"], Some("3")), run(12));
        assert!(parse(&["--cache-size", "0"], None).is_err());
        assert!(parse(&["--cache-size"], None).is_err());
        assert!(parse(&["--unknown"], None).is_err());
    }
}
