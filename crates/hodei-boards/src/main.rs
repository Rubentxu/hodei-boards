//! Hodei Boards binary entry point.
//!
//! Composes the local CLI surface (init, config, task list/view). Server and
//! write surfaces belong to other increments of the program.

#![forbid(unsafe_code)]

use std::process::ExitCode;

fn main() -> ExitCode {
    hodei_boards::cli::run(std::env::args().skip(1))
}
