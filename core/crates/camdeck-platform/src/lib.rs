//! OS backends implementing `camdeck_core::backend::{Platform, ControlBackend}`:
//! V4L2 + `UVCIOC_CTRL_QUERY` on Linux, Kernel Streaming (`IKsControl`) on Windows.

// The Linux module's pure helpers (ioctl encoding, CID mapping, sysfs parsing) also build for tests on any Unix
// host; its syscall layer is gated inside on target_os = "linux".
#[cfg(any(target_os = "linux", all(test, unix)))]
pub mod linux;
// Likewise for Windows: wire formats, unit conversions and the backend logic are pure and tested on any host;
// only `windows/sys.rs` calls the OS.
#[cfg(any(windows, test))]
pub mod windows;

/// The backend for the OS this was built for.
#[cfg(target_os = "linux")]
pub type Native = linux::LinuxPlatform;
#[cfg(windows)]
pub type Native = windows::WindowsPlatform;
