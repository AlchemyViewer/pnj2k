//! Why a command failed, and the exit code that says so.

use std::process::ExitCode;

/// Exit code for a failure to read, parse, decode, encode or write.
const FAILED: u8 = 1;

/// Why a command failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// Something failed, and every message has been printed already.
    Reported,
}

impl Failure {
    /// Prints the failure and gives its exit code.
    pub(crate) fn exit(self) -> ExitCode {
        match self {
            Self::Reported => ExitCode::from(FAILED),
        }
    }
}
