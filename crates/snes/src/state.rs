//! Save states in `intact-state`'s format, marked as this core's.

pub use intact_state::{Format, Header, Layout, Reader, Snapshot, StateError, fingerprint, snapshot, snapshot_enum};

// The version is bumped by hand when a field keeps its name and type but changes what it means.
pub(crate) const FORMAT: Format = Format::new(*b"INTACTSN", 2);
