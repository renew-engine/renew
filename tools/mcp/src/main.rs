//! `renew-mcp`: the Model Context Protocol server, on standard input and
//! output.

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

const USAGE: &str =
    "usage: renew-mcp [--root <dir>] [--engine <dir>] [--timeout-secs <n>] [--allow-network]

A Model Context Protocol server over stdio for one renew game project.

  --root <dir>        the project directory every path is confined to (default: here)
  --engine <dir>      the engine checkout to read crate documentation from
                      (default: found above the root, beside it, or where this was built)
  --timeout-secs <n>  the longest one build or run may take (default 900)
  --allow-network     let cargo download missing dependencies (default: cargo runs --offline)
  --version           print the version
  --help              print this text
";

fn main() -> ExitCode {
    let mut root: Option<PathBuf> = None;
    let mut engine: Option<PathBuf> = None;
    let mut timeout = Duration::from_mins(15);
    let mut allow_network = false;
    let mut arguments = std::env::args().skip(1);
    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--root" => root = arguments.next().map(PathBuf::from),
            "--engine" => engine = arguments.next().map(PathBuf::from),
            "--timeout-secs" => {
                match arguments.next().and_then(|value| value.parse::<u64>().ok()) {
                    Some(secs) if secs > 0 => timeout = Duration::from_secs(secs),
                    _ => {
                        return usage_error(
                            "--timeout-secs needs a whole number of seconds above 0",
                        );
                    }
                }
            }
            "--allow-network" => allow_network = true,
            "--version" => {
                println!("renew-mcp {}", env!("CARGO_PKG_VERSION"));
                return ExitCode::SUCCESS;
            }
            "--help" | "-h" => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            other => return usage_error(&format!("unknown argument `{other}`")),
        }
    }
    let root = match root {
        Some(root) => root,
        None => match std::env::current_dir() {
            Ok(dir) => dir,
            Err(error) => {
                return usage_error(&format!("cannot read the working directory: {error}"));
            }
        },
    };
    let root = match root.canonicalize() {
        Ok(root) if root.is_dir() => renew_cli::tasks::project::strip_verbatim(root),
        _ => return usage_error(&format!("--root {}: not a directory", root.display())),
    };
    let engine = match engine {
        Some(engine) if renew_cli::tasks::project::is_engine(&engine) => Some(engine),
        Some(engine) => {
            return usage_error(&format!(
                "--engine {}: not a renew engine checkout",
                engine.display()
            ));
        }
        None => None,
    };
    let mut config = renew_mcp::Config::new(root.clone());
    config.engine = engine;
    config.timeout = timeout;
    config.allow_network = allow_network;
    eprintln!(
        "renew-mcp {}: serving {} over stdio (protocol {})",
        env!("CARGO_PKG_VERSION"),
        root.display(),
        renew_mcp::PROTOCOL_VERSION
    );
    let stdin = std::io::stdin();
    match renew_mcp::serve(stdin.lock(), std::io::stdout(), config) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("renew-mcp: reading standard input failed: {error}");
            ExitCode::FAILURE
        }
    }
}

fn usage_error(message: &str) -> ExitCode {
    eprint!("renew-mcp: {message}\n\n{USAGE}");
    ExitCode::from(2)
}
