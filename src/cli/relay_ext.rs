//! Relay extension command.
//!
//! This module routes `tekdek relay-ext <serve|cli|install>` to the library.
//! `serve` answers on standard input and output; see `tekdek::relay_ext`.

use std::{
    io::{self, BufReader, Read},
    process::ExitCode,
};

/// Runs one `tekdek relay-ext` command line and returns its exit code.
pub(super) fn run(arguments: &[String], input: &mut impl Read) -> ExitCode {
    let mut input = BufReader::new(input);
    let mut output = io::stdout().lock();
    ExitCode::from(tekdek::relay_ext::run(arguments, &mut input, &mut output))
}
