//! Linux backend: uvcvideo through V4L2 controls and `UVCIOC_CTRL_QUERY`.
//!
//! - Standard CT/PU controls go through `VIDIOC_QUERYCTRL` / `VIDIOC_G_EXT_CTRLS` / `VIDIOC_S_EXT_CTRLS`, mapped by
//!   control `id` in [`controls`]; values are converted to UVC units so results match macOS.
//! - Extension-unit controls go through `UVCIOC_CTRL_QUERY` with the descriptor's unit ID. No root needed.
//! - Discovery walks `/sys/class/video4linux`, keeps one uvcvideo capture node per USB device, and parses the
//!   VideoControl topology from the USB device's sysfs `descriptors` file ([`sysfs`]).
//!
//! [`sys`], [`controls`] and [`sysfs`] are pure and also compiled for tests on non-Linux hosts; only the
//! syscall layer (`device`) is Linux-only.
//!
//! Hotplug is not implemented here. The natural route is a `NETLINK_KOBJECT_UEVENT` socket (or libudev's monitor)
//! filtered on `SUBSYSTEM=video4linux`, re-running [`LinuxPlatform::enumerate`] on add/remove.

pub mod controls;
pub mod sys;
pub mod sysfs;

#[cfg(target_os = "linux")]
mod device;
#[cfg(target_os = "linux")]
pub use device::{LinuxBackend, LinuxPlatform};
