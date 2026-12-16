//! Kernel ABI for the handful of V4L2 / uvcvideo ioctls the Linux backend uses: request-number encoding and
//! `#[repr(C)]` mirrors of the uapi structs. Pure data, no syscalls, so the layout tests run on any host.
//!
//! Sources (torvalds/linux master):
//! - `include/uapi/asm-generic/ioctl.h`: `_IOC(dir,type,nr,size)` = dir<<30 | size<<16 | type<<8 | nr,
//!   `_IOC_SIZEBITS` 14, `_IOC_WRITE` 1, `_IOC_READ` 2. x86, x86_64, arm, aarch64, riscv and loongarch use this
//!   generic encoding; powerpc, mips, sparc and alpha do not (3 direction bits, 13 size bits), so those are refused
//!   at compile time below instead of silently issuing wrong request numbers.
//! - `include/uapi/linux/uvcvideo.h`: `struct uvc_xu_control_query`, `UVCIOC_CTRL_QUERY = _IOWR('u', 0x21, ...)`.
//! - `include/uapi/linux/videodev2.h`: `v4l2_capability`, `v4l2_queryctrl`, `v4l2_querymenu` (packed),
//!   `v4l2_ext_control` (packed), `v4l2_ext_controls`, and the `VIDIOC_*` numbers.

#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "mips",
        target_arch = "mips64",
        target_arch = "sparc",
        target_arch = "sparc64"
    )
))]
compile_error!("camdeck-platform: this architecture does not use the asm-generic ioctl encoding; add its _IOC layout");

pub const IOC_WRITE: u32 = 1;
pub const IOC_READ: u32 = 2;
const IOC_SIZEBITS: u32 = 14;

/// `_IOC(dir, type, nr, size)` from asm-generic/ioctl.h.
pub const fn ioc(dir: u32, ty: u8, nr: u8, size: usize) -> u32 {
    assert!(size < (1 << IOC_SIZEBITS), "ioctl argument too large for _IOC_SIZEBITS");
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr as u32
}

/// `_IOR(type, nr, T)`.
pub const fn ior<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_READ, ty, nr, size_of::<T>())
}

/// `_IOWR(type, nr, T)`.
pub const fn iowr<T>(ty: u8, nr: u8) -> u32 {
    ioc(IOC_READ | IOC_WRITE, ty, nr, size_of::<T>())
}

/// `struct uvc_xu_control_query` (uvcvideo.h). Natural C alignment: 3 x u8, pad, u16, pad to pointer, pointer.
#[repr(C)]
#[derive(Debug)]
pub struct UvcXuControlQuery {
    pub unit: u8,
    pub selector: u8,
    /// UVC request code (`UVC_GET_CUR` 0x81 … `UVC_GET_DEF` 0x87, `UVC_SET_CUR` 0x01).
    pub query: u8,
    pub size: u16,
    pub data: *mut u8,
}

pub const UVCIOC_CTRL_QUERY: u32 = iowr::<UvcXuControlQuery>(b'u', 0x21);
/// `UVC_SET_CUR` (uvcvideo.h); GET_* codes match `camdeck_core::backend::Query::code`.
pub const UVC_SET_CUR: u8 = 0x01;

#[repr(C)]
#[derive(Debug)]
pub struct V4l2Capability {
    pub driver: [u8; 16],
    pub card: [u8; 32],
    pub bus_info: [u8; 32],
    pub version: u32,
    pub capabilities: u32,
    pub device_caps: u32,
    pub reserved: [u32; 3],
}

impl V4l2Capability {
    pub const fn zeroed() -> Self {
        Self {
            driver: [0; 16],
            card: [0; 32],
            bus_info: [0; 32],
            version: 0,
            capabilities: 0,
            device_caps: 0,
            reserved: [0; 3],
        }
    }

    /// The capabilities of this node: `device_caps` when the driver fills it, else the whole-device field.
    pub fn node_caps(&self) -> u32 {
        if self.capabilities & V4L2_CAP_DEVICE_CAPS != 0 { self.device_caps } else { self.capabilities }
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct V4l2Queryctrl {
    pub id: u32,
    pub ctrl_type: u32,
    pub name: [u8; 32],
    pub minimum: i32,
    pub maximum: i32,
    pub step: i32,
    pub default_value: i32,
    pub flags: u32,
    pub reserved: [u32; 2],
}

impl V4l2Queryctrl {
    pub const fn new(id: u32) -> Self {
        Self {
            id,
            ctrl_type: 0,
            name: [0; 32],
            minimum: 0,
            maximum: 0,
            step: 0,
            default_value: 0,
            flags: 0,
            reserved: [0; 2],
        }
    }
}

/// `struct v4l2_querymenu`, `__attribute__((packed))`; the 32-byte union is `name[32]` / `__s64 value`.
#[repr(C, packed)]
#[derive(Debug)]
pub struct V4l2Querymenu {
    pub id: u32,
    pub index: u32,
    pub name_or_value: [u8; 32],
    pub reserved: u32,
}

impl V4l2Querymenu {
    pub const fn new(id: u32, index: u32) -> Self {
        Self { id, index, name_or_value: [0; 32], reserved: 0 }
    }
}

/// `struct v4l2_ext_control`, `__attribute__((packed))`. The 8-byte union holds `__s32 value` in its first four
/// bytes (native endian) for INTEGER / BOOLEAN / MENU controls, so it is kept as raw bytes and accessed through
/// [`V4l2ExtControl::value`] / [`V4l2ExtControl::new`], which is correct on either endianness.
#[repr(C, packed)]
#[derive(Debug)]
pub struct V4l2ExtControl {
    pub id: u32,
    pub size: u32,
    pub reserved2: [u32; 1],
    pub union_bytes: [u8; 8],
}

impl V4l2ExtControl {
    pub fn new(id: u32, value: i32) -> Self {
        let mut union_bytes = [0u8; 8];
        union_bytes[..4].copy_from_slice(&value.to_ne_bytes());
        Self { id, size: 0, reserved2: [0], union_bytes }
    }

    pub fn value(&self) -> i32 {
        let b = self.union_bytes;
        i32::from_ne_bytes([b[0], b[1], b[2], b[3]])
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct V4l2ExtControls {
    /// Union of `ctrl_class` / `which`; 0 = `V4L2_CTRL_WHICH_CUR_VAL`, which also allows mixing control classes.
    pub which: u32,
    pub count: u32,
    pub error_idx: u32,
    pub request_fd: i32,
    pub reserved: [u32; 1],
    pub controls: *mut V4l2ExtControl,
}

pub const V4L2_CTRL_WHICH_CUR_VAL: u32 = 0;

pub const VIDIOC_QUERYCAP: u32 = ior::<V4l2Capability>(b'V', 0);
pub const VIDIOC_QUERYCTRL: u32 = iowr::<V4l2Queryctrl>(b'V', 36);
pub const VIDIOC_QUERYMENU: u32 = iowr::<V4l2Querymenu>(b'V', 37);
pub const VIDIOC_G_EXT_CTRLS: u32 = iowr::<V4l2ExtControls>(b'V', 71);
pub const VIDIOC_S_EXT_CTRLS: u32 = iowr::<V4l2ExtControls>(b'V', 72);

pub const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
pub const V4L2_CAP_META_CAPTURE: u32 = 0x0080_0000;
pub const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;

pub const V4L2_CTRL_FLAG_DISABLED: u32 = 0x0001;
pub const V4L2_CTRL_FLAG_READ_ONLY: u32 = 0x0004;
pub const V4L2_CTRL_FLAG_INACTIVE: u32 = 0x0010;
pub const V4L2_CTRL_FLAG_WRITE_ONLY: u32 = 0x0040;

/// A NUL-terminated fixed-size C string field as UTF-8 (lossy).
pub fn c_field(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packed_and_fixed_struct_sizes_match_uapi() {
        assert_eq!(size_of::<V4l2Capability>(), 104);
        assert_eq!(size_of::<V4l2Queryctrl>(), 68);
        assert_eq!(size_of::<V4l2Querymenu>(), 44);
        assert_eq!(size_of::<V4l2ExtControl>(), 20);
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn request_numbers_match_known_lp64_values() {
        assert_eq!(size_of::<UvcXuControlQuery>(), 16);
        assert_eq!(size_of::<V4l2ExtControls>(), 32);
        assert_eq!(UVCIOC_CTRL_QUERY, 0xC010_7521);
        assert_eq!(VIDIOC_QUERYCAP, 0x8068_5600);
        assert_eq!(VIDIOC_QUERYCTRL, 0xC044_5624);
        assert_eq!(VIDIOC_QUERYMENU, 0xC02C_5625);
        assert_eq!(VIDIOC_G_EXT_CTRLS, 0xC020_5647);
        assert_eq!(VIDIOC_S_EXT_CTRLS, 0xC020_5648);
    }

    #[test]
    fn xu_query_field_offsets() {
        assert_eq!(std::mem::offset_of!(UvcXuControlQuery, size), 4);
        // u8,u8,u8,pad,u16 ends at 6; the pointer is 4- or 8-aligned, so it lands at 8 on both ILP32 and LP64.
        assert_eq!(std::mem::offset_of!(UvcXuControlQuery, data), 8);
    }

    #[test]
    fn ioc_encoding_matches_32_bit_xu_layout() {
        // 32-bit userspace: the struct is 8 bytes, so the same ioctl encodes as 0xC0087521.
        assert_eq!(ioc(IOC_READ | IOC_WRITE, b'u', 0x21, 8), 0xC008_7521);
    }

    #[test]
    fn ext_control_value_round_trips() {
        assert_eq!(V4l2ExtControl::new(1, -36000).value(), -36000);
        assert_eq!(V4l2ExtControl::new(1, i32::MAX).value(), i32::MAX);
    }

    #[test]
    fn node_caps_prefers_device_caps() {
        let mut c = V4l2Capability::zeroed();
        c.capabilities = V4L2_CAP_DEVICE_CAPS | V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_META_CAPTURE;
        c.device_caps = V4L2_CAP_META_CAPTURE;
        assert_eq!(c.node_caps(), V4L2_CAP_META_CAPTURE);
        c.capabilities = V4L2_CAP_VIDEO_CAPTURE;
        assert_eq!(c.node_caps(), V4L2_CAP_VIDEO_CAPTURE);
    }

    #[test]
    fn c_field_stops_at_nul() {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(b"uvcvideo");
        assert_eq!(c_field(&b), "uvcvideo");
        assert_eq!(c_field(b"abc"), "abc");
    }
}
