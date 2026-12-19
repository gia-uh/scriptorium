use std::io;

#[derive(Debug)]
pub(super) struct CoverageFault(pub String);

impl std::fmt::Display for CoverageFault {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for CoverageFault {}

pub(super) fn coverage<T>(result: io::Result<T>) -> scriptorium_core::Result<T> {
    result
        .map_err(|error| CoverageFault(format!("Filesystem watch coverage failed: {error}")).into())
}

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Observation {
    Change,
    CoverageLost(&'static str),
}
