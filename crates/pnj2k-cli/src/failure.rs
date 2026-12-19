//! Why a command failed, and the exit code that says so.

use std::fmt::Display;
use std::io::{ErrorKind, Write as _};
use std::path::Path;
use std::process::ExitCode;

/// Exit code for a failure to read, parse, decode, encode or write.
const FAILED: u8 = 1;
/// Exit code for arguments that cannot be met, as clap uses for its own.
const USAGE: u8 = 2;

/// Why a command failed.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The arguments, or what they ask of the input, cannot be met.
    Usage(String),
    /// Reading, parsing, decoding, encoding or writing failed.
    Failed(String),
    /// Something failed, and every message has been printed already.
    Reported,
    /// The arguments cannot be met, and every message has been printed
    /// already.
    ReportedUsage,
    /// Standard output's reader has gone, as `head` goes once it has its
    /// lines: there is no one left to tell, and nothing has failed.
    OutputClosed,
}

impl Failure {
    /// A usage failure.
    pub(crate) fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    /// A failure of `what` on the file at `path`, because of `why`.
    pub(crate) fn failed(path: &Path, what: &str, why: impl Display) -> Self {
        Self::Failed(format!("{}: {what}: {why}", path.display()))
    }

    /// A failure of the codec on the file at `path`: a usage failure where
    /// the request does not fit the image, as a reduction past its levels,
    /// components it lacks or a comment Latin-9 cannot hold, and otherwise
    /// a failure.
    pub(crate) fn codec(path: &Path, what: &str, error: &pnj2k::Error) -> Self {
        let usage = matches!(
            error,
            pnj2k::Error::InvalidRequest(_)
                | pnj2k::Error::InvalidParameter(_)
                | pnj2k::Error::InvalidImage(_)
        );
        let message = format!("{}: {what}: {error}", path.display());
        if usage {
            Self::Usage(message)
        } else {
            Self::Failed(message)
        }
    }

    /// What went wrong, where it has not been printed already.
    pub(crate) fn message(&self) -> Option<&str> {
        match self {
            Self::Usage(message) | Self::Failed(message) => Some(message),
            Self::Reported | Self::ReportedUsage | Self::OutputClosed => None,
        }
    }

    /// Prints what failed of several files, and gives what it comes to:
    /// nothing where no file failed, a usage failure where the arguments
    /// could not be met for any that did, and otherwise a failure.
    pub(crate) fn of_files<'a>(failures: impl Iterator<Item = &'a Self>) -> Result<(), Self> {
        let mut outcome = Ok(());
        for failure in failures {
            failure.print();
            outcome = match (failure, outcome) {
                (Self::Usage(_), Ok(()) | Err(Self::ReportedUsage)) => Err(Self::ReportedUsage),
                _ => Err(Self::Reported),
            };
        }
        outcome
    }

    fn print(&self) {
        if let Some(message) = self.message() {
            eprintln!("error: {message}");
        }
    }

    /// Prints the failure and gives its exit code.
    pub(crate) fn exit(self) -> ExitCode {
        self.print();
        match self {
            Self::Usage(_) | Self::ReportedUsage => ExitCode::from(USAGE),
            Self::Failed(_) | Self::Reported => ExitCode::from(FAILED),
            Self::OutputClosed => ExitCode::SUCCESS,
        }
    }
}

/// Reads the file at `path`.
pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, Failure> {
    std::fs::read(path).map_err(|e| Failure::failed(path, "cannot read", e))
}

/// Writes `bytes` to the file at `path`. A write that fails part way
/// leaves no file there, where it would leave the start of one that a
/// later step could take for whole.
pub(crate) fn write_file(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let failed = |e| Failure::failed(path, "cannot write", e);
    let mut file = std::fs::File::create(path).map_err(failed)?;
    let written = file.write_all(bytes).and_then(|()| file.flush());
    if let Err(e) = written {
        // Only a file this call made or emptied, never a device or a pipe.
        let regular = file.metadata().is_ok_and(|m| m.is_file());
        drop(file);
        if regular {
            let _ = std::fs::remove_file(path);
        }
        return Err(failed(e));
    }
    Ok(())
}

/// Fails, as a usage error, where `output` names a file one of `inputs`
/// names, however spelt: each command reads its inputs whole before it
/// writes, but its output would replace an input, and a write that then
/// failed part way would leave neither ([`write_file`]).
///
/// An output that does not exist yet is no input. Two names of one file
/// by a hard link are not told apart.
pub(crate) fn not_an_input<'a>(
    inputs: impl IntoIterator<Item = &'a Path>,
    output: &Path,
) -> Result<(), Failure> {
    let Ok(written) = std::fs::canonicalize(output) else {
        return Ok(());
    };
    for input in inputs {
        if std::fs::canonicalize(input).is_ok_and(|read| read == written) {
            return Err(Failure::usage(format!(
                "{}: the output is the input {}; name another file",
                output.display(),
                input.display()
            )));
        }
    }
    Ok(())
}

/// Writes `text` to standard output.
pub(crate) fn print(text: impl Display) -> Result<(), Failure> {
    let mut out = std::io::stdout().lock();
    written(write!(out, "{text}").and_then(|()| out.flush()))
}

/// Writes `text` and a line's end to standard output.
pub(crate) fn println(text: impl Display) -> Result<(), Failure> {
    let mut out = std::io::stdout().lock();
    written(writeln!(out, "{text}").and_then(|()| out.flush()))
}

/// What a write to standard output comes to: a reader that has gone ends
/// the command quietly, and any other error fails it.
fn written(result: std::io::Result<()>) -> Result<(), Failure> {
    match result {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Err(Failure::OutputClosed),
        Err(e) => Err(Failure::Failed(format!(
            "cannot write to standard output: {e}"
        ))),
    }
}

/// Prints what a parse or decode of the file at `path` worked around.
pub(crate) fn print_warnings(path: &Path, warnings: &[pnj2k::Warning]) {
    for w in warnings {
        warn(path, w);
    }
}

/// Prints a warning about the file at `path` to standard error.
pub(crate) fn warn(path: &Path, what: impl Display) {
    eprintln!("warning: {}: {what}", path.display());
}
