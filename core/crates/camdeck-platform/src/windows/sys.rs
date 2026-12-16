//! The only file that calls Windows: device handles, `DeviceIoControl`, and Configuration Manager lookups.
//! Nothing in here can run on the build host; every function is exercised only by `WINDOWS-TESTING.md`.

use super::backend::{self, KsDevice, KsError};
use super::{ks, path};
use camdeck_core::backend::{BackendError, DeviceInfo, Result};
use camdeck_core::topology::{self, Topology};
use camdeck_core::transport::Scheduler;
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_List_SizeW, CM_Get_Device_Interface_ListW,
    CM_Get_Device_Interface_PropertyW, CM_Get_Parent, CM_LOCATE_DEVNODE_NORMAL, CM_Locate_DevNodeW, CONFIGRET, CR_BUFFER_SMALL, CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_Address, DEVPKEY_Device_BusReportedDeviceDesc, DEVPKEY_Device_DeviceDesc, DEVPKEY_Device_FriendlyName, DEVPKEY_Device_InstanceId,
    DEVPKEY_Device_LocationInfo, DEVPKEY_DeviceInterface_FriendlyName, DEVPROPTYPE,
};
use windows::Win32::Foundation::{CloseHandle, DEVPROPKEY, GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;
use windows::core::{GUID, PCWSTR};

/// Our hand-written KS / USB definitions must equal the ones generated from the Windows SDK metadata.
/// A mismatch fails `cargo check --target x86_64-pc-windows-msvc`.
mod sdk_cross_check {
    use super::ks;
    use windows::Win32::Devices::Usb as usb;
    use windows::Win32::Media::KernelStreaming as sdk;

    const fn same(ours: &ks::Guid, theirs: &windows::core::GUID) -> bool {
        ours.to_u128() == theirs.to_u128()
    }

    const _: () = {
        assert!(ks::IOCTL_KS_PROPERTY == sdk::IOCTL_KS_PROPERTY);
        assert!(ks::KSPROPERTY_TYPE_GET == sdk::KSPROPERTY_TYPE_GET);
        assert!(ks::KSPROPERTY_TYPE_SET == sdk::KSPROPERTY_TYPE_SET);
        assert!(ks::KSPROPERTY_TYPE_SETSUPPORT == sdk::KSPROPERTY_TYPE_SETSUPPORT);
        assert!(ks::KSPROPERTY_TYPE_BASICSUPPORT == sdk::KSPROPERTY_TYPE_BASICSUPPORT);
        assert!(ks::KSPROPERTY_TYPE_DEFAULTVALUES == sdk::KSPROPERTY_TYPE_DEFAULTVALUES);
        assert!(ks::KSPROPERTY_TYPE_TOPOLOGY == sdk::KSPROPERTY_TYPE_TOPOLOGY);
        assert!(ks::KSPROPERTY_MEMBER_RANGES == sdk::KSPROPERTY_MEMBER_RANGES);
        assert!(ks::KSPROPERTY_MEMBER_STEPPEDRANGES == sdk::KSPROPERTY_MEMBER_STEPPEDRANGES);
        assert!(ks::KSPROPERTY_MEMBER_VALUES == sdk::KSPROPERTY_MEMBER_VALUES);
        assert!(ks::KSPROPERTY_MEMBER_FLAG_DEFAULT == sdk::KSPROPERTY_MEMBER_FLAG_DEFAULT);
        assert!(ks::KSPROPERTY_TOPOLOGY_NODES as i32 == sdk::KSPROPERTY_TOPOLOGY_NODES.0);

        assert!(same(&ks::KSPROPSETID_TOPOLOGY, &sdk::KSPROPSETID_Topology));
        assert!(same(&ks::KSNODETYPE_DEV_SPECIFIC, &sdk::KSNODETYPE_DEV_SPECIFIC));
        assert!(same(&ks::KSCATEGORY_VIDEO_CAMERA, &sdk::KSCATEGORY_VIDEO_CAMERA));
        assert!(same(&ks::PROPSETID_VIDCAP_VIDEOPROCAMP, &sdk::PROPSETID_VIDCAP_VIDEOPROCAMP));
        assert!(same(&ks::PROPSETID_VIDCAP_CAMERACONTROL, &sdk::PROPSETID_VIDCAP_CAMERACONTROL));
        assert!(same(&ks::GUID_DEVINTERFACE_USB_HUB, &usb::GUID_DEVINTERFACE_USB_HUB));

        assert!(ks::KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_CONTRAST as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_CONTRAST.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_HUE as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_HUE.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_SATURATION as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_SATURATION.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_SHARPNESS as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_SHARPNESS.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_GAMMA as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_GAMMA.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_BACKLIGHT_COMPENSATION as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_BACKLIGHT_COMPENSATION.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_GAIN as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_GAIN.0);
        assert!(ks::KSPROPERTY_VIDEOPROCAMP_POWERLINE_FREQUENCY as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_POWERLINE_FREQUENCY.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_PAN as i32 == sdk::KSPROPERTY_CAMERACONTROL_PAN.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_TILT as i32 == sdk::KSPROPERTY_CAMERACONTROL_TILT.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_ROLL as i32 == sdk::KSPROPERTY_CAMERACONTROL_ROLL.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_ZOOM as i32 == sdk::KSPROPERTY_CAMERACONTROL_ZOOM.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_EXPOSURE as i32 == sdk::KSPROPERTY_CAMERACONTROL_EXPOSURE.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_FOCUS as i32 == sdk::KSPROPERTY_CAMERACONTROL_FOCUS.0);
        assert!(ks::KSPROPERTY_CAMERACONTROL_PANTILT as i32 == sdk::KSPROPERTY_CAMERACONTROL_PANTILT.0);
        assert!(ks::FLAGS_AUTO as i32 == sdk::KSPROPERTY_CAMERACONTROL_FLAGS_AUTO);
        assert!(ks::FLAGS_MANUAL as i32 == sdk::KSPROPERTY_CAMERACONTROL_FLAGS_MANUAL);
        assert!(ks::FLAGS_AUTO as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_FLAGS_AUTO);
        assert!(ks::FLAGS_MANUAL as i32 == sdk::KSPROPERTY_VIDEOPROCAMP_FLAGS_MANUAL);

        assert!(ks::KSPROPERTY_SIZE == size_of::<sdk::KSIDENTIFIER>());
        assert!(ks::KSP_NODE_SIZE == size_of::<sdk::KSP_NODE>());
        assert!(ks::CONTROL_SIZE == size_of::<sdk::KSPROPERTY_CAMERACONTROL_S>());
        assert!(ks::CONTROL_SIZE == size_of::<sdk::KSPROPERTY_CAMERACONTROL_S2>());
        assert!(ks::CONTROL_SIZE == size_of::<sdk::KSPROPERTY_VIDEOPROCAMP_S>());
        assert!(ks::DESCRIPTION_SIZE == size_of::<sdk::KSPROPERTY_DESCRIPTION>());
        assert!(ks::MEMBERSHEADER_SIZE == size_of::<sdk::KSPROPERTY_MEMBERSHEADER>());
        assert!(16 == size_of::<sdk::KSPROPERTY_STEPPING_LONG>());
        assert!(8 == size_of::<sdk::KSMULTIPLE_ITEM>());
        assert!(core::mem::offset_of!(sdk::KSP_NODE, NodeId) == 24);
        assert!(core::mem::offset_of!(sdk::KSPROPERTY_CAMERACONTROL_S, Value) == 24);
        assert!(core::mem::offset_of!(sdk::KSPROPERTY_CAMERACONTROL_S, Flags) == 28);
        assert!(core::mem::offset_of!(sdk::KSPROPERTY_CAMERACONTROL_S, Capabilities) == 32);
        assert!(core::mem::offset_of!(sdk::KSPROPERTY_CAMERACONTROL_S2, Value2) == 36);
        assert!(core::mem::offset_of!(sdk::KSPROPERTY_DESCRIPTION, MembersListCount) == 32);

        assert!(ks::IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION == usb::IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION);
        assert!(ks::USB_DESCRIPTOR_REQUEST_HEADER == core::mem::offset_of!(usb::USB_DESCRIPTOR_REQUEST, Data));
    };
}

fn guid(g: &ks::Guid) -> GUID {
    GUID::from_u128(g.to_u128())
}

fn hresult(e: &windows::core::Error) -> u32 {
    e.code().0 as u32
}

/// An open device (a KS filter or a USB hub).
///
/// Opened without `FILE_FLAG_OVERLAPPED`, so the I/O manager runs one request at a time on it and each
/// `DeviceIoControl` returns only when its request has completed.
pub struct DeviceHandle(HANDLE);

// SAFETY: a kernel file handle is process-wide, not tied to the thread that opened it, and
// `DeviceIoControl` / `CloseHandle` may be called on it from any thread. No COM object is involved.
unsafe impl Send for DeviceHandle {}
// SAFETY: concurrent `DeviceIoControl` calls on one synchronous handle are serialized by the I/O manager.
unsafe impl Sync for DeviceHandle {}

impl DeviceHandle {
    fn open(device_path: &str, access: u32) -> std::result::Result<Self, u32> {
        let wide = path::to_wide(device_path);
        // SAFETY: `wide` is NUL-terminated and outlives the call; the other arguments are plain values.
        let handle = unsafe {
            CreateFileW(PCWSTR(wide.as_ptr()), access, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None)
        };
        handle.map(DeviceHandle).map_err(|e| hresult(&e))
    }

    /// Opens a camera's KS filter for control only. This creates a filter instance, not a pin, so no
    /// stream is started and none is taken away from an app that is streaming.
    ///
    /// Read/write access is what KsProxy asks for. `IOCTL_KS_PROPERTY` is `FILE_ANY_ACCESS`, so if that
    /// is denied a handle with no data access can still carry property requests.
    pub fn open_filter(device_path: &str) -> std::result::Result<Self, u32> {
        const E_ACCESS_DENIED: u32 = ks::hresult_from_win32(5);
        match Self::open(device_path, (GENERIC_READ | GENERIC_WRITE).0) {
            Err(E_ACCESS_DENIED) => Self::open(device_path, 0),
            other => other,
        }
    }

    fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> std::result::Result<usize, KsError> {
        let mut returned = 0u32;
        let out = (!output.is_empty()).then(|| output.as_mut_ptr().cast::<core::ffi::c_void>());
        // SAFETY: both buffers are live for the call and their lengths are passed alongside; `returned`
        // is a valid out-pointer; no OVERLAPPED is used because the handle is synchronous.
        let result = unsafe {
            DeviceIoControl(self.0, code, Some(input.as_ptr().cast()), input.len() as u32, out, output.len() as u32, Some(&mut returned), None)
        };
        match result {
            Ok(()) => Ok(returned as usize),
            Err(e) if hresult(&e) == ks::E_MORE_DATA => Err(KsError::MoreData(returned as usize)),
            Err(e) => Err(KsError::Os(hresult(&e))),
        }
    }
}

impl Drop for DeviceHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

impl KsDevice for DeviceHandle {
    fn property(&self, request: &[u8], data: &mut [u8]) -> std::result::Result<usize, KsError> {
        self.ioctl(ks::IOCTL_KS_PROPERTY, request, data)
    }
}

/// Present device interfaces of a class, optionally only those of one device instance.
fn interface_list(class: &ks::Guid, device_id: Option<&str>) -> std::result::Result<Vec<String>, CONFIGRET> {
    let class = guid(class);
    let id = device_id.map(path::to_wide);
    let id_ptr = || id.as_ref().map_or(PCWSTR::null(), |w| PCWSTR(w.as_ptr()));
    // The list can grow between the size call and the list call; retry a few times.
    for _ in 0..4 {
        let mut len = 0u32;
        // SAFETY: `len` is a valid out-pointer, `class` a valid GUID, `id_ptr()` NUL-terminated or null.
        let cr = unsafe { CM_Get_Device_Interface_List_SizeW(&mut len, &class, id_ptr(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) };
        if cr != CR_SUCCESS {
            return Err(cr);
        }
        let mut buf = vec![0u16; len as usize];
        // SAFETY: `buf` is writable for the `len` characters the wrapper passes as its length.
        let cr = unsafe { CM_Get_Device_Interface_ListW(&class, id_ptr(), &mut buf, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) };
        match cr {
            CR_SUCCESS => return Ok(path::parse_multi_sz(&buf)),
            CR_BUFFER_SMALL => continue,
            other => return Err(other),
        }
    }
    Err(CR_BUFFER_SMALL)
}

/// Reads one device property into `u16` storage (aligned for strings; integers are read from its bytes).
fn property_words(mut read: impl FnMut(Option<*mut u8>, &mut u32) -> CONFIGRET) -> Option<Vec<u16>> {
    let mut size = 0u32;
    if read(None, &mut size) != CR_BUFFER_SMALL || size == 0 {
        return None;
    }
    let mut buf = vec![0u16; (size as usize).div_ceil(2)];
    let mut size = (buf.len() * 2) as u32;
    (read(Some(buf.as_mut_ptr().cast()), &mut size) == CR_SUCCESS).then(|| {
        buf.truncate((size as usize).div_ceil(2));
        buf
    })
}

fn devnode_words(devinst: u32, key: &DEVPROPKEY) -> Option<Vec<u16>> {
    property_words(|buf, size| {
        let mut kind = DEVPROPTYPE(0);
        // SAFETY: `buf` is null (size query) or writable for `*size` bytes; the out-pointers are valid.
        unsafe { CM_Get_DevNode_PropertyW(devinst, key, &mut kind, buf, size, 0) }
    })
}

fn devnode_string(devinst: u32, key: &DEVPROPKEY) -> Option<String> {
    devnode_words(devinst, key).map(|w| path::from_wide(&w)).filter(|s| !s.is_empty())
}

fn devnode_u32(devinst: u32, key: &DEVPROPKEY) -> Option<u32> {
    let w = devnode_words(devinst, key)?;
    (w.len() >= 2).then(|| w[0] as u32 | (w[1] as u32) << 16)
}

fn interface_string(interface_path: &str, key: &DEVPROPKEY) -> Option<String> {
    let wide = path::to_wide(interface_path);
    property_words(|buf, size| {
        let mut kind = DEVPROPTYPE(0);
        // SAFETY: `wide` is NUL-terminated; `buf` is null or writable for `*size` bytes.
        unsafe { CM_Get_Device_Interface_PropertyW(PCWSTR(wide.as_ptr()), key, &mut kind, buf, size, 0) }
    })
    .map(|w| path::from_wide(&w))
    .filter(|s| !s.is_empty())
}

fn locate(instance_id: &str) -> Option<u32> {
    let wide = path::to_wide(instance_id);
    let mut devinst = 0u32;
    // SAFETY: `wide` is NUL-terminated and `devinst` a valid out-pointer.
    (unsafe { CM_Locate_DevNodeW(&mut devinst, PCWSTR(wide.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) } == CR_SUCCESS).then_some(devinst)
}

fn parent(devinst: u32) -> Option<u32> {
    let mut up = 0u32;
    // SAFETY: `up` is a valid out-pointer.
    (unsafe { CM_Get_Parent(&mut up, devinst, 0) } == CR_SUCCESS).then_some(up)
}

/// Walks up from the camera's device node to the USB device node the hub enumerated: the node itself for
/// a single-function camera, its parent for a function (`&MI_xx`) of a composite device.
fn usb_device_node(mut devinst: u32) -> Option<(u32, String)> {
    for _ in 0..4 {
        let id = devnode_string(devinst, &DEVPKEY_Device_InstanceId)?;
        if path::is_usb_device_instance(&id) {
            return Some((devinst, id));
        }
        devinst = parent(devinst)?;
    }
    None
}

/// The device's configuration descriptor 0, read through its parent hub with
/// `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION` (what USBView does; the hub answers from the device
/// without disturbing the function driver, and no elevation is needed).
fn configuration_descriptor(usb_devinst: u32) -> Option<Vec<u8>> {
    // For a USB device, the bus address PnP records is the hub port it is plugged into.
    let port = devnode_u32(usb_devinst, &DEVPKEY_Device_Address)
        .filter(|p| *p > 0 && *p != u32::MAX)
        .or_else(|| devnode_string(usb_devinst, &DEVPKEY_Device_LocationInfo).and_then(|l| path::port_from_location(&l)))?;
    let hub_id = devnode_string(parent(usb_devinst)?, &DEVPKEY_Device_InstanceId)?;
    let hub_path = interface_list(&ks::GUID_DEVINTERFACE_USB_HUB, Some(&hub_id)).ok()?.into_iter().next()?;
    let hub = DeviceHandle::open(&hub_path, GENERIC_WRITE.0).ok()?;

    let read = |len: u16| -> Option<Vec<u8>> {
        let request = ks::descriptor_request(port, ks::USB_CONFIGURATION_DESCRIPTOR_TYPE, 0, len);
        let mut reply = request.clone();
        // The hub driver turns this into a GET_DESCRIPTOR control transfer to the camera: pace it.
        let n = Scheduler::shared()
            .perform(|| hub.ioctl(ks::IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, &request, &mut reply))
            .ok()?;
        let data = reply.get(ks::USB_DESCRIPTOR_REQUEST_HEADER..n)?;
        (data.len() >= 4 && data[1] == ks::USB_CONFIGURATION_DESCRIPTOR_TYPE).then(|| data.to_vec())
    };
    // The 9-byte configuration descriptor carries wTotalLength of the whole blob.
    let head = read(9)?;
    let total = u16::from_le_bytes([head[2], head[3]]);
    if total < 9 {
        return None;
    }
    let mut full = read(total)?;
    full.truncate(total as usize);
    Some(full)
}

fn device_name(interface_path: &str, camera: u32, usb: Option<u32>) -> String {
    interface_string(interface_path, &DEVPKEY_DeviceInterface_FriendlyName)
        .or_else(|| devnode_string(camera, &DEVPKEY_Device_FriendlyName))
        .or_else(|| usb.and_then(|d| devnode_string(d, &DEVPKEY_Device_BusReportedDeviceDesc)))
        .or_else(|| devnode_string(camera, &DEVPKEY_Device_DeviceDesc))
        .unwrap_or_else(|| "UVC Camera".to_string())
}

/// The descriptor's topology when the hub lets us read it, else whatever the KS filter answers for.
/// `interface` is the function's first interface (`MI_xx`), which for a UVC function is its VideoControl
/// interface, so each camera of a multi-function device gets only its own units.
/// `None`: not a UVC camera (descriptor without a VideoControl interface) or nothing answered.
fn device_topology(interface_path: &str, usb: Option<u32>, interface: Option<u8>) -> Option<Topology> {
    if let Some(descriptor) = usb.and_then(configuration_descriptor) {
        let parsed = topology::parse_interface(&descriptor, interface);
        return parsed.has_video_control.then_some(parsed);
    }
    let filter = DeviceHandle::open_filter(interface_path).ok()?;
    let probed = backend::probe_topology(&filter, &Scheduler::shared());
    probed.has_video_control.then_some(probed)
}

/// Every present USB camera under `KSCATEGORY_VIDEO_CAMERA`.
pub fn enumerate() -> Result<Vec<DeviceInfo>> {
    let paths = interface_list(&ks::KSCATEGORY_VIDEO_CAMERA, None)
        .map_err(|cr| BackendError::Io { code: cr.0 as i64, context: "CM_Get_Device_Interface_List(KSCATEGORY_VIDEO_CAMERA), CONFIGRET".into() })?;
    let mut out = Vec::new();
    for interface_path in paths {
        // Built-in MIPI cameras and virtual cameras have no USB IDs and no UVC units; skip them.
        let Some(ids) = path::parse_usb_ids(&interface_path) else { continue };
        let Some(camera) = interface_string(&interface_path, &DEVPKEY_Device_InstanceId).and_then(|id| locate(&id)) else { continue };
        let usb = usb_device_node(camera);
        let Some(topology) = device_topology(&interface_path, usb.as_ref().map(|u| u.0), ids.interface) else { continue };
        out.push(DeviceInfo {
            vendor_id: ids.vendor_id,
            product_id: ids.product_id,
            name: device_name(&interface_path, camera, usb.as_ref().map(|u| u.0)),
            serial_number: usb.as_ref().and_then(|u| path::serial_from_instance_id(&u.1)),
            path: interface_path,
            topology,
        });
    }
    Ok(out)
}
