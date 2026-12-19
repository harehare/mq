//! Fallback for platforms without an OS-level backend.

use super::Policy;

pub(super) fn apply(_: &Policy) -> Result<(), String> {
    Err("OS-level sandbox is only supported on Linux".to_string())
}
