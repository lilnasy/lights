//! One-line diagnostics on stderr, which launchd appends to the daemon's log.

use std::fmt;
use std::io::Write;

/// Write `message` as one line, prefixed with the crate name.
pub(crate) fn line(message: fmt::Arguments<'_>) {
    // A failed write to stderr has nowhere better to be reported.
    let _ = writeln!(std::io::stderr().lock(), "lights-bonjour: {message}");
}
