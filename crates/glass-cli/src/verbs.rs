//! Automation-API verbs.
//!
//! The implementation is split by responsibility so each module stays
//! below the project size ceiling. This facade preserves the existing
//! `verbs::name` call sites in `main.rs`.

mod automation;
mod patch_device;

pub use automation::*;
pub use patch_device::*;
