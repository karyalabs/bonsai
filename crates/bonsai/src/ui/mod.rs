//! gpuicn components, re-exported from the `gpuicn` crate.
//! `gpuicn eject <component>` copies one here to edit; its `pub mod` replaces the crate's.
pub use gpuicn::*;
pub mod app_theme;
// Ejected (2026-12 redesign): ranks matches instead of filtering in place.
pub mod command;
// Ejected (2026-12 redesign): picks how hunks are separated.
pub mod diff;
