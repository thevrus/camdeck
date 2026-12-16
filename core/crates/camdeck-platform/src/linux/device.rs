//! The syscall half of the Linux backend: open, ioctl, enumerate. Linux only.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use std::cell::Cell;

use camdeck_core::backend::{BackendError, ControlBackend, DeviceInfo, Permit, Platform, Query, Result, UsbLink};
use camdeck_core::control::StandardControl;
use camdeck_core::topology::{self, ExtensionUnit};

use super::controls::{self, Conversion, V4l2Mapping};
use super::sys::*;
use super::sysfs;

const UVC_DRIVER: &str = "uvcvideo";

/// errno -> [`BackendError`]: the node or device vanished (ENODEV after unplug, ENXIO) is `Gone`.
fn errno_error(code: i32, context: impl Into<String>) -> BackendError {
    match code {
        libc::ENODEV | libc::ENXIO => BackendError::Gone,
        _ => BackendError::Io { code: i64::from(code), context: context.into() },
    }
}

fn io_error(e: &std::io::Error, context: impl Into<String>) -> BackendError {
    errno_error(e.raw_os_error().unwrap_or(libc::EIO), context)
}

/// `ioctl(fd, req, arg)`, retried on EINTR; returns errno on failure.
///
/// # Safety
/// `T` must be the exact struct the kernel expects for `req`, and any pointers inside it must be valid for the
/// sizes they declare for the duration of the call.
unsafe fn ioctl<T>(fd: &File, req: u32, arg: &mut T) -> std::result::Result<(), i32> {
    loop {
        // SAFETY: forwarded from the caller's contract; `arg` is a live, exclusive reference.
        let r = unsafe { libc::ioctl(fd.as_raw_fd(), req as libc::Ioctl, arg as *mut T) };
        if r >= 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if e != libc::EINTR {
            return Err(e);
        }
    }
}

/// Opens a V4L2 node for control access only. O_NONBLOCK, no format/buffer ioctls: this never claims or starts
/// the stream, so another application can keep streaming.
fn open_node(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(path)
}

fn query_cap(fd: &File) -> std::result::Result<V4l2Capability, i32> {
    let mut cap = V4l2Capability::zeroed();
    // SAFETY: VIDIOC_QUERYCAP takes a `struct v4l2_capability`, mirrored by `V4l2Capability`.
    unsafe { ioctl(fd, VIDIOC_QUERYCAP, &mut cap) }?;
    Ok(cap)
}

/// A uvcvideo node that carries the video capture function (the driver's per-stream metadata nodes report only
/// `V4L2_CAP_META_CAPTURE` and implement neither control ioctls nor `UVCIOC_CTRL_QUERY`).
fn is_uvc_capture(cap: &V4l2Capability) -> bool {
    c_field(&cap.driver) == UVC_DRIVER && cap.node_caps() & V4L2_CAP_VIDEO_CAPTURE != 0
}

/// Discovers uvcvideo cameras through `/sys/class/video4linux` and `/dev/videoN`.
#[derive(Clone, Debug)]
pub struct LinuxPlatform {
    sysfs_root: PathBuf,
    dev_root: PathBuf,
}

impl Default for LinuxPlatform {
    fn default() -> Self {
        Self { sysfs_root: PathBuf::from("/sys"), dev_root: PathBuf::from("/dev") }
    }
}

impl LinuxPlatform {
    pub fn new() -> Self {
        Self::default()
    }

    /// Alternative roots (containers, tests).
    pub fn with_roots(sysfs_root: impl Into<PathBuf>, dev_root: impl Into<PathBuf>) -> Self {
        Self { sysfs_root: sysfs_root.into(), dev_root: dev_root.into() }
    }

    /// USB link facts for an enumerated camera, from sysfs `version` and `speed`. `None` if unavailable.
    pub fn usb_link(&self, device: &DeviceInfo) -> Option<UsbLink> {
        sysfs::usb_link(&self.sysfs_root, node_name(&device.path)?)
    }
}

fn node_name(path: &str) -> Option<&str> {
    Path::new(path).file_name()?.to_str()
}

impl Platform for LinuxPlatform {
    type Backend = LinuxBackend;

    /// One entry per USB camera: its lowest-numbered uvcvideo capture node. Metadata nodes and further capture
    /// nodes of the same USB device are skipped. Nodes that cannot be opened are skipped too, unless every
    /// uvcvideo node failed with a permission error, which is reported so the user learns about the `video` group.
    fn enumerate(&self) -> Result<Vec<DeviceInfo>> {
        let nodes = sysfs::video_nodes(&self.sysfs_root)
            .map_err(|e| io_error(&e, format!("reading {}/class/video4linux", self.sysfs_root.display())))?;
        // One entry per (USB device, VideoControl interface): a multi-function device has one camera per function.
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut denied = None;
        for (_, node) in nodes {
            if sysfs::driver_name(&self.sysfs_root, &node).as_deref() != Some(UVC_DRIVER) {
                continue;
            }
            let Some(usb_dir) = sysfs::usb_device_dir(&self.sysfs_root, &node) else { continue };
            let interface = sysfs::interface_number(&self.sysfs_root, &node);
            if seen.contains(&(usb_dir.clone(), interface)) {
                continue;
            }
            let path = self.dev_root.join(&node);
            let cap = match open_node(&path) {
                Ok(fd) => match query_cap(&fd) {
                    Ok(cap) => cap,
                    Err(_) => continue,
                },
                Err(e) => {
                    if matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM)) {
                        denied.get_or_insert_with(|| path.display().to_string());
                    }
                    continue;
                }
            };
            if !is_uvc_capture(&cap) {
                continue;
            }
            let Some(attrs) = sysfs::read_usb_attrs(&usb_dir) else { continue };
            seen.insert((usb_dir, interface));
            let name = attrs.product.clone().unwrap_or_else(|| {
                let card = c_field(&cap.card);
                if card.is_empty() { "UVC Camera".to_owned() } else { card }
            });
            out.push(DeviceInfo {
                vendor_id: attrs.vendor_id,
                product_id: attrs.product_id,
                name,
                serial_number: attrs.serial,
                path: path.display().to_string(),
                topology: topology::parse_interface(&attrs.config_descriptor, interface),
            });
        }
        match denied {
            Some(path) if out.is_empty() => {
                Err(BackendError::Io { code: i64::from(libc::EACCES), context: format!("opening {path}") })
            }
            _ => Ok(out),
        }
    }

    /// Opens `device.path` and checks it is still the same camera: after a replug `/dev/videoN` can belong to
    /// another device, which is reported as `Gone`. Vendor/product id, serial number and topology must all
    /// match what enumeration saw (the topology drives the forbidden-selector guard, so a stale one is unsafe).
    /// Only QUERYCAP (a driver query) touches the node; everything else is sysfs.
    fn open(&self, device: &DeviceInfo) -> Result<LinuxBackend> {
        let path = Path::new(&device.path);
        let fd = open_node(path).map_err(|e| match e.raw_os_error() {
            // The node itself vanished (unplug removes /dev/videoN).
            Some(libc::ENOENT) => BackendError::Gone,
            _ => io_error(&e, format!("opening {}", device.path)),
        })?;
        let cap = query_cap(&fd).map_err(|e| errno_error(e, format!("VIDIOC_QUERYCAP on {}", device.path)))?;
        if !is_uvc_capture(&cap) {
            return Err(BackendError::Gone);
        }
        let node = node_name(&device.path).ok_or(BackendError::Gone)?;
        let dir = sysfs::usb_device_dir(&self.sysfs_root, node).ok_or(BackendError::Gone)?;
        let attrs = sysfs::read_usb_attrs(&dir).ok_or(BackendError::Gone)?;
        let interface = sysfs::interface_number(&self.sysfs_root, node);
        let same = attrs.vendor_id == device.vendor_id
            && attrs.product_id == device.product_id
            && attrs.serial == device.serial_number
            && topology::parse_interface(&attrs.config_descriptor, interface) == device.topology;
        if !same {
            return Err(BackendError::Gone);
        }
        Ok(LinuxBackend { fd, path: device.path.clone() })
    }
}

/// One open uvcvideo node. The fd closes on drop. `File` is `Send + Sync`, and every call is a single ioctl
/// on a private argument, so concurrent calls are safe (the transport serializes them anyway).
#[derive(Debug)]
pub struct LinuxBackend {
    fd: File,
    path: String,
}

/// One backend call's pacing: the permit covers the first ioctl, [`Permit::pace`] each later one (a
/// QUERYCTRL can make uvcvideo fill its GET_MIN/MAX/RES/DEF cache, a QUERYMENU walk is one ioctl per entry).
struct Req<'a> {
    permit: &'a Permit<'a>,
    first: Cell<bool>,
}

impl<'a> Req<'a> {
    fn new(permit: &'a Permit<'a>) -> Self {
        Req { permit, first: Cell::new(true) }
    }

    fn before(&self) {
        if !self.first.replace(false) {
            self.permit.pace();
        }
    }
}

impl LinuxBackend {
    fn call<T>(&self, r: &Req<'_>, req: u32, arg: &mut T, what: &str) -> Result<()> {
        r.before();
        // SAFETY: every caller in this module pairs `req` with its matching `sys` struct and keeps any buffer the
        // struct points at alive and correctly sized across the call.
        unsafe { ioctl(&self.fd, req, arg) }.map_err(|e| errno_error(e, format!("{what} on {}", self.path)))
    }

    fn query_ctrl(&self, r: &Req<'_>, id: u32) -> Result<V4l2Queryctrl> {
        let mut q = V4l2Queryctrl::new(id);
        self.call(r, VIDIOC_QUERYCTRL, &mut q, "VIDIOC_QUERYCTRL")?;
        if q.flags & V4L2_CTRL_FLAG_DISABLED != 0 {
            return Err(BackendError::Unsupported(format!("V4L2 control {id:#x} is disabled by the driver")));
        }
        Ok(q)
    }

    fn get_current(&self, r: &Req<'_>, cids: &[u32]) -> Result<Vec<i32>> {
        let mut ctrls: Vec<V4l2ExtControl> = cids.iter().map(|&id| V4l2ExtControl::new(id, 0)).collect();
        let mut req = V4l2ExtControls {
            which: V4L2_CTRL_WHICH_CUR_VAL,
            count: ctrls.len() as u32,
            error_idx: 0,
            request_fd: 0,
            reserved: [0],
            controls: ctrls.as_mut_ptr(),
        };
        self.call(r, VIDIOC_G_EXT_CTRLS, &mut req, "VIDIOC_G_EXT_CTRLS")?;
        Ok(ctrls.iter().map(V4l2ExtControl::value).collect())
    }

    /// All values in one VIDIOC_S_EXT_CTRLS: uvcvideo batches controls that share a UVC control (PAN + TILT)
    /// into a single SET_CUR at commit (uvc_v4l2.c `uvc_ioctl_s_try_ext_ctrls` -> `uvc_ctrl_commit`).
    fn set_current(&self, r: &Req<'_>, pairs: &[(u32, i32)]) -> Result<()> {
        let mut ctrls: Vec<V4l2ExtControl> = pairs.iter().map(|&(id, v)| V4l2ExtControl::new(id, v)).collect();
        let mut req = V4l2ExtControls {
            which: V4L2_CTRL_WHICH_CUR_VAL,
            count: ctrls.len() as u32,
            error_idx: 0,
            request_fd: 0,
            reserved: [0],
            controls: ctrls.as_mut_ptr(),
        };
        self.call(r, VIDIOC_S_EXT_CTRLS, &mut req, "VIDIOC_S_EXT_CTRLS")
    }

    /// Menu indices in [min, max] that VIDIOC_QUERYMENU accepts (uvcvideo returns EINVAL for modes the device's
    /// GET_RES bitmap lacks).
    fn menu_indices(&self, r: &Req<'_>, q: &V4l2Queryctrl) -> Result<Vec<u32>> {
        // A broken driver could report a huge range; each entry is a paced ioctl under the serial lock.
        const MAX_MENU_ENTRIES: i32 = 64;
        let (lo, hi) = (q.minimum.max(0), q.maximum.max(0));
        if hi - lo >= MAX_MENU_ENTRIES {
            return Err(BackendError::Unsupported(format!("V4L2 menu {:#x} reports {} entries", q.id, hi - lo + 1)));
        }
        let mut out = Vec::new();
        for index in lo..=hi {
            let mut m = V4l2Querymenu::new(q.id, index as u32);
            match self.call(r, VIDIOC_QUERYMENU, &mut m, "VIDIOC_QUERYMENU") {
                Ok(()) => out.push(index as u32),
                Err(BackendError::Io { code, .. }) if code == i64::from(libc::EINVAL) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    fn ae_mode_get(&self, r: &Req<'_>, cid: u32, query: Query) -> Result<i64> {
        let bad =
            |v: i64| BackendError::Io { code: i64::from(libc::ERANGE), context: format!("ae-mode menu value {v}") };
        match query {
            Query::Cur => {
                let v = i64::from(self.get_current(r, &[cid])?[0]);
                controls::ae_mode_to_uvc(v).ok_or_else(|| bad(v))
            }
            Query::Def => {
                let v = i64::from(self.query_ctrl(r, cid)?.default_value);
                controls::ae_mode_to_uvc(v).ok_or_else(|| bad(v))
            }
            Query::Res => Ok(controls::ae_mode_res_bitmap(self.menu_indices(r, &self.query_ctrl(r, cid)?)?)),
            // UVC defines no GET_MIN/GET_MAX for AE mode (the device would stall); V4L2's menu bounds are indices.
            _ => Err(BackendError::Unsupported(format!("{query:?} on ae-mode"))),
        }
    }
}

fn mapping(control: &StandardControl) -> Result<V4l2Mapping> {
    controls::v4l2_mapping(control.id)
        .ok_or_else(|| BackendError::Unsupported(format!("{} has no V4L2 control in uvcvideo", control.id)))
}

impl ControlBackend for LinuxBackend {
    /// Values in UVC units. Min/Max/Res/Def come from VIDIOC_QUERYCTRL (`minimum`/`maximum`/`step`/
    /// `default_value`), which uvcvideo fills from the device's GET_MIN/MAX/RES/DEF. `Info` is derived from the
    /// QUERYCTRL flags (see [`controls::derive_info`]) and `Len` is the control's fixed UVC payload size; both
    /// are a single value.
    fn standard_get(&self, permit: &Permit<'_>, control: &StandardControl, query: Query) -> Result<Vec<i64>> {
        let m = mapping(control)?;
        let r = &Req::new(permit);
        if m.conversion == Conversion::AeMode {
            return Ok(vec![self.ae_mode_get(r, m.cids[0], query)?]);
        }
        match query {
            Query::Cur => Ok(self.get_current(r, m.cids)?.into_iter().map(|v| controls::from_v4l2(control, v)).collect()),
            Query::Len => Ok(vec![control.size as i64]),
            Query::Info => {
                let flags =
                    m.cids.iter().map(|&id| self.query_ctrl(r, id).map(|q| q.flags)).collect::<Result<Vec<_>>>()?;
                Ok(vec![controls::derive_info(&flags)])
            }
            Query::Min | Query::Max | Query::Res | Query::Def => m
                .cids
                .iter()
                .map(|&id| {
                    let q = self.query_ctrl(r, id)?;
                    let v = match query {
                        Query::Min => q.minimum,
                        Query::Max => q.maximum,
                        Query::Res => q.step,
                        _ => q.default_value,
                    };
                    Ok(controls::from_v4l2(control, v))
                })
                .collect(),
        }
    }

    /// Note: uvcvideo clamps to [min, max] and rounds to the step before SET_CUR (uvc_ctrl.c `uvc_ctrl_clamp`),
    /// where macOS sends the raw value.
    fn standard_set(&self, permit: &Permit<'_>, control: &StandardControl, values: &[i64]) -> Result<()> {
        let m = mapping(control)?;
        if values.len() < m.cids.len() {
            return Err(BackendError::Io {
                code: i64::from(libc::EINVAL),
                context: format!("{} needs {} values, got {}", control.id, m.cids.len(), values.len()),
            });
        }
        let pairs = m
            .cids
            .iter()
            .zip(values)
            .map(|(&id, &uvc)| {
                let v = match m.conversion {
                    Conversion::AeMode => controls::ae_mode_from_uvc(uvc),
                    Conversion::Identity => Some(uvc),
                };
                v.and_then(controls::to_v4l2)
                    .map(|v| (id, v))
                    .ok_or_else(|| BackendError::Unsupported(format!("{} value {uvc} via V4L2", control.id)))
            })
            .collect::<Result<Vec<_>>>()?;
        self.set_current(&Req::new(permit), &pairs)
    }

    /// UVCIOC_CTRL_QUERY. The driver requires `size` to equal the control's length, except GET_LEN (2) and
    /// GET_INFO (1), which are forced here so callers can pass any `len` for those, as on macOS.
    fn xu_get(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, query: Query, len: usize) -> Result<Vec<u8>> {
        let size = match query {
            Query::Len => 2,
            Query::Info => 1,
            _ => len,
        };
        let size16 = u16::try_from(size)
            .map_err(|_| BackendError::Unsupported(format!("XU transfer of {size} bytes exceeds 65535")))?;
        let mut buf = vec![0u8; size];
        let mut q =
            UvcXuControlQuery { unit: unit.id, selector, query: query.code(), size: size16, data: buf.as_mut_ptr() };
        self.call(&Req::new(permit), UVCIOC_CTRL_QUERY, &mut q, "UVCIOC_CTRL_QUERY")?;
        Ok(buf)
    }

    fn xu_set(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, data: &[u8]) -> Result<()> {
        let size = u16::try_from(data.len())
            .map_err(|_| BackendError::Unsupported(format!("XU transfer of {} bytes exceeds 65535", data.len())))?;
        // The kernel only reads the buffer for SET_CUR; a copy avoids handing it a `*mut` to borrowed data.
        let mut buf = data.to_vec();
        let mut q = UvcXuControlQuery { unit: unit.id, selector, query: UVC_SET_CUR, size, data: buf.as_mut_ptr() };
        self.call(&Req::new(permit), UVCIOC_CTRL_QUERY, &mut q, "UVCIOC_CTRL_QUERY SET_CUR")
    }
}
