//! `wire dump`: a captured binary frame, readable.

use std::{io::Write, path::Path};

use super::{Failure, Invocation, Outcome};

pub(super) fn dump(
    invocation: &Invocation,
    path: &Path,
    out: &mut dyn Write,
) -> Result<Outcome, Failure> {
    let bytes = std::fs::read(path).map_err(|error| {
        Failure::Internal(format!(
            "could not read the frame file '{}': {error}",
            path.display()
        ))
    })?;
    let frame = loom_protocol::dump_frame(&bytes).map_err(|error| {
        Failure::Usage(format!(
            "'{}' is not a Loom wire frame: {error}",
            path.display()
        ))
    })?;
    if !invocation.globals.json {
        writeln!(out, "{frame:#}")
            .map_err(|error| Failure::Internal(format!("could not write the frame: {error}")))?;
    }
    Ok(Outcome::new(frame, None))
}
