//! Hodei Boards binary entry point.
//!
//! Bootstrap composition: this binary proves the workspace builds and
//! answers `--help`/`--version`. It implements no board behaviour yet;
//! that work is tracked in the `HDB-*` backlog of `hodei-boards-home`.

#![forbid(unsafe_code)]

use std::process::ExitCode;

const USAGE: &str = "\
hodei-boards — Hodei Boards (bootstrap)

Usage: hodei-boards [OPTIONS]

Options:
  -h, --help     Print this help and exit
  -V, --version  Print version and build identity and exit
";

fn version_line() -> String {
    format!(
        "{} {} (core: {})",
        hodei_boards_core::product_name(),
        env!("CARGO_PKG_VERSION"),
        hodei_boards_core::product_name()
    )
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next() {
        None => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(arg) if arg == "-h" || arg == "--help" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        Some(arg) if arg == "-V" || arg == "--version" => {
            println!("{}", version_line());
            ExitCode::SUCCESS
        }
        Some(arg) => {
            eprintln!("error: unexpected argument '{arg}'\n\n{USAGE}");
            ExitCode::from(2)
        }
    }
}
