//! Windows backend: Kernel Streaming property requests to the system UVC driver (usbvideo.sys).
//!
//! Nothing here has run on Windows: it is checked by the compiler for `x86_64-pc-windows-msvc` and by
//! host tests against a fake KS device. `WINDOWS-TESTING.md` lists what a person with a camera must confirm.
//!
//! # Design
//!
//! **Transport: a file handle and `IOCTL_KS_PROPERTY`, no COM.** `IKsControl::KsProperty` is KsProxy's
//! wrapper around `DeviceIoControl(handle, IOCTL_KS_PROPERTY, …)` on the filter's file handle; Microsoft
//! documents the IOCTL as an application interface ("An application can use IOCTL_KS_PROPERTY to get or
//! set properties", [ioctl]). Going to the handle directly means:
//! - no stream: `CreateFile` on the device interface creates a KS *filter* instance; streams are *pins*,
//!   which are never created here;
//! - `Send + Sync` for free: a kernel handle belongs to the process, not a thread or COM apartment, so
//!   there is no `CoInitializeEx`, no marshalling and no dedicated COM thread;
//! - no Media Foundation source to activate (which goes through the Frame Server and the camera-privacy
//!   consent path and takes hundreds of milliseconds).
//!
//! The price: requests bypass the Frame Server and any vendor Device MFT, so a property set a vendor
//! implements only in a DMFT is unreachable. UVC extension units are served by usbvideo.sys itself.
//!
//! **Discovery: Configuration Manager.** `CM_Get_Device_Interface_List(KSCATEGORY_VIDEO_CAMERA)` yields
//! the same symbolic links Media Foundation reports, and each is directly openable. VID/PID come from the
//! link, the serial number from the USB device node's instance ID.
//!
//! **Topology: the real USB configuration descriptor**, read through the parent hub with
//! `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION` ([hub]) and parsed by `camdeck_core::topology::parse`,
//! exactly as on macOS. KS alone cannot provide it: it can confirm a property-set GUID it is asked about
//! but cannot list the GUIDs a device has, and it knows nothing of UVC unit IDs or `bmControls`. If the
//! hub read fails, a reduced topology is probed from KS (standard controls only, see
//! [`backend::probe_topology`]).
//!
//! **Extension units: matched to KS nodes by GUID.** usbvideo.sys exposes each XU as a topology node whose
//! property set is the XU's GUID and whose property IDs are the selectors ([xu]); the set exists "only on
//! the node, and not on the filter", so every XU request is a `KSP_NODE` with `KSPROPERTY_TYPE_TOPOLOGY`.
//! Node IDs are positions in the filter's node list, not UVC unit IDs, so [`backend::resolve_xu_nodes`]
//! asks each `KSNODETYPE_DEV_SPECIFIC` node whether it serves the unit's GUID.
//!
//! | `xu_get` query | KS request                                              | Basis                         |
//! |----------------|---------------------------------------------------------|-------------------------------|
//! | `Cur`          | `GET | TOPOLOGY`, buffer of `len`                       | documented [xu-sample]        |
//! | `Len`          | `GET | TOPOLOGY`, no buffer → `ERROR_MORE_DATA` + size  | documented [xu-sample]        |
//! | `Info`         | `BASICSUPPORT | TOPOLOGY`, 4 bytes → access flags       | generic KS; XU use unverified |
//! | `Min/Max/Res`  | `BASICSUPPORT | TOPOLOGY` → `step|min|max` after headers| librealsense practice         |
//! | `Def`          | `DEFAULTVALUES | TOPOLOGY`                              | librealsense practice; MS says unsupported for arbitrary lengths [xu] |
//!
//! **Standard controls** go to the filter as `KSPROPERTY_CAMERACONTROL_S` / `KSPROPERTY_VIDEOPROCAMP_S`;
//! [`convert`] holds the per-control mapping and the unit conversions, with sources.
//!
//! **Errors**: `GetLastError` is reported as `HRESULT_FROM_WIN32` in `BackendError::Io`; the codes in
//! [`ks::is_gone`] become `BackendError::Gone`.
//!
//! [ioctl]: https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ks/ni-ks-ioctl_ks_property
//! [hub]: https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/usbioctl/ni-usbioctl-ioctl_usb_get_descriptor_from_node_connection
//! [xu]: https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/extension-unit-plug-in-architecture
//! [xu-sample]: https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/sample-extension-unit-plug-in-dll

pub mod backend;
pub mod convert;
pub mod ks;
pub mod path;
#[cfg(windows)]
mod sys;

pub use backend::{KsBackend, KsDevice, KsError};

/// An opened camera on Windows.
#[cfg(windows)]
pub type WindowsBackend = KsBackend<sys::DeviceHandle>;

/// Camera discovery and opening on Windows. Stateless.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowsPlatform;

#[cfg(windows)]
impl camdeck_core::backend::Platform for WindowsPlatform {
    type Backend = WindowsBackend;

    fn enumerate(&self) -> camdeck_core::backend::Result<Vec<camdeck_core::backend::DeviceInfo>> {
        sys::enumerate()
    }

    fn open(&self, device: &camdeck_core::backend::DeviceInfo) -> camdeck_core::backend::Result<Self::Backend> {
        use camdeck_core::backend::BackendError;
        let filter = sys::DeviceHandle::open_filter(&device.path).map_err(|hr| {
            if ks::is_gone(hr) { BackendError::Gone } else { BackendError::Io { code: hr as i64, context: format!("open {}", device.path) } }
        })?;
        Ok(KsBackend::new(filter, &device.topology))
    }
}
