//! Platform-neutral UVC camera control for Camdeck on Windows and Linux.
//! The Swift `UVCKit` remains the macOS implementation; vendor profiles (`Sources/UVCKit/Resources/Profiles`)
//! and test fixtures are shared so the two stay in step.
//!
//! Not publishable on its own: the bundled profiles are embedded with `include_str!` from
//! `Sources/UVCKit/Resources/Profiles` and the tests read `Tests/UVCKitTests/Fixtures`, both outside this
//! crate, so it only builds inside the Camdeck repository.
//!
//! Safety model: every request goes through [`transport::Transport`], which refuses forbidden extension-unit
//! selectors (some brick or mode-switch a camera) and paces requests process-wide (too many per second
//! crashed one). [`backend::ControlBackend`] methods require a [`transport::Permit`] that only the transport
//! can create, so neither can be bypassed. The `fake` feature exposes `Permit::for_tests` for backend tests
//! and must never be enabled in a shipping build.

pub mod backend;
pub mod control;
pub mod device;
pub mod profile;
pub mod topology;
pub mod transport;

#[cfg(any(test, feature = "fake"))]
pub mod fake;

#[cfg(test)]
mod tests;
