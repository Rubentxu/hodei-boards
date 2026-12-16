//! Hodei Boards binary entry point.
//!
//! Bootstrap composition: this binary proves the workspace builds and
//! answers `--help`/`--version` with its build identity. It implements no
//! board behaviour yet; that work is tracked in the `HDB-*` backlog of
//! `hodei-boards-home`.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use hodei_boards::build_info::{usage, version_line};

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    match args.next() {
        None => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Some(arg) if arg == "-h" || arg == "--help" => {
            print!("{}", usage());
            ExitCode::SUCCESS
        }
        Some(arg) if arg == "-V" || arg == "--version" => {
            println!("{}", version_line());
            ExitCode::SUCCESS
        }
        Some(arg) => {
            eprintln!("error: unexpected argument '{arg}'\n\n{}", usage());
            ExitCode::from(2)
        }
    }
}
