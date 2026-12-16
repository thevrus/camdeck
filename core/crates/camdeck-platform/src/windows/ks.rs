//! Kernel Streaming wire formats: GUIDs, property requests and replies as plain bytes.
//!
//! Everything here is pure and compiles on every host, so the layouts are unit-tested on macOS and
//! cross-checked against the `windows` crate's generated definitions at compile time on Windows
//! (`sys.rs`, `const _: () = assert!(..)`). Layouts come from `ks.h` / `ksmedia.h`:
//!
//! ```text
//! KSPROPERTY (= KSIDENTIFIER)      { GUID Set; ULONG Id; ULONG Flags; }                    24 bytes, align 8
//! KSP_NODE                         { KSPROPERTY Property; ULONG NodeId; ULONG Reserved; }  32 bytes
//! KSPROPERTY_CAMERACONTROL_S       { KSPROPERTY; LONG Value; ULONG Flags; ULONG Capabilities; }          40 (36 + pad)
//! KSPROPERTY_VIDEOPROCAMP_S        same layout as KSPROPERTY_CAMERACONTROL_S
//! KSPROPERTY_CAMERACONTROL_S2      { KSPROPERTY; LONG Value1; ULONG Flags; ULONG Capabilities; LONG Value2; }  40
//! KSPROPERTY_DESCRIPTION           { ULONG AccessFlags; ULONG DescriptionSize; KSIDENTIFIER PropTypeSet;
//!                                    ULONG MembersListCount; ULONG Reserved; }             40 bytes
//! KSPROPERTY_MEMBERSHEADER         { ULONG MembersFlags; ULONG MembersSize; ULONG MembersCount; ULONG Flags; } 16
//! KSPROPERTY_STEPPING_LONG         { ULONG SteppingDelta; ULONG Reserved; LONG Min; LONG Max; }           16
//! KSMULTIPLE_ITEM                  { ULONG Size; ULONG Count; }                             8 bytes
//! ```

use std::fmt;

/// A Windows `GUID`. Its in-memory layout (first three fields little-endian) is exactly the 16 bytes of a
/// UVC `guidExtensionCode`, so the canonical string of an [`ExtensionUnit::guid`] round-trips through here.
///
/// [`ExtensionUnit::guid`]: camdeck_core::topology::ExtensionUnit
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Guid {
    pub data1: u32,
    pub data2: u16,
    pub data3: u16,
    pub data4: [u8; 8],
}

impl Guid {
    pub const fn from_u128(v: u128) -> Self {
        Guid {
            data1: (v >> 96) as u32,
            data2: (v >> 80) as u16,
            data3: (v >> 64) as u16,
            data4: (v as u64).to_be_bytes(),
        }
    }

    pub const fn to_u128(&self) -> u128 {
        ((self.data1 as u128) << 96)
            | ((self.data2 as u128) << 80)
            | ((self.data3 as u128) << 64)
            | u64::from_be_bytes(self.data4) as u128
    }

    /// Parses `xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`, any case, with or without braces.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('{').and_then(|t| t.strip_suffix('}')).unwrap_or(s);
        let parts: Vec<&str> = s.split('-').collect();
        let lens = [8, 4, 4, 4, 12];
        if parts.len() != 5 || parts.iter().zip(lens).any(|(p, n)| p.len() != n) {
            return None;
        }
        if !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_hexdigit())) {
            return None;
        }
        u128::from_str_radix(&parts.concat(), 16).ok().map(Self::from_u128)
    }

    /// The struct as it lies in memory on Windows (and on the UVC wire).
    pub fn to_bytes(&self) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[0..4].copy_from_slice(&self.data1.to_le_bytes());
        b[4..6].copy_from_slice(&self.data2.to_le_bytes());
        b[6..8].copy_from_slice(&self.data3.to_le_bytes());
        b[8..16].copy_from_slice(&self.data4);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        if b.len() < 16 {
            return None;
        }
        Some(Guid {
            data1: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            data2: u16::from_le_bytes([b[4], b[5]]),
            data3: u16::from_le_bytes([b[6], b[7]]),
            data4: [b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]],
        })
    }
}

/// Canonical lowercase form, the same string `camdeck_core::topology` stores.
impl fmt::Display for Guid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.data4;
        write!(
            f,
            "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
            self.data1, self.data2, self.data3, d[0], d[1], d[2], d[3], d[4], d[5], d[6], d[7]
        )
    }
}

// --- ks.h ---------------------------------------------------------------------------------------

/// `CTL_CODE(FILE_DEVICE_KS = 0x2F, 0, METHOD_NEITHER = 3, FILE_ANY_ACCESS = 0)`.
pub const IOCTL_KS_PROPERTY: u32 = 0x002F_0003;

pub const KSPROPERTY_TYPE_GET: u32 = 0x0000_0001;
pub const KSPROPERTY_TYPE_SET: u32 = 0x0000_0002;
pub const KSPROPERTY_TYPE_SETSUPPORT: u32 = 0x0000_0100;
pub const KSPROPERTY_TYPE_BASICSUPPORT: u32 = 0x0000_0200;
pub const KSPROPERTY_TYPE_DEFAULTVALUES: u32 = 0x0001_0000;
/// The request is a `KSP_NODE` addressed to a topology node instead of the filter.
pub const KSPROPERTY_TYPE_TOPOLOGY: u32 = 0x1000_0000;

pub const KSPROPERTY_MEMBER_RANGES: u32 = 1;
pub const KSPROPERTY_MEMBER_STEPPEDRANGES: u32 = 2;
pub const KSPROPERTY_MEMBER_VALUES: u32 = 3;
pub const KSPROPERTY_MEMBER_FLAG_DEFAULT: u32 = 1;

pub const KSPROPSETID_TOPOLOGY: Guid = Guid::from_u128(0x720d4ac0_7533_11d0_a5d6_28db04c10000);
pub const KSPROPERTY_TOPOLOGY_NODES: u32 = 1;
/// Node type usbvideo.sys gives every extension unit.
pub const KSNODETYPE_DEV_SPECIFIC: Guid = Guid::from_u128(0x941c7ac0_c559_11d0_8a2b_00a0c9255ac1);

/// Device interface class of video cameras (Windows 10+; what Media Foundation enumerates).
pub const KSCATEGORY_VIDEO_CAMERA: Guid = Guid::from_u128(0xe5323777_f976_4f5b_9b55_b94699c46e44);

// --- ksmedia.h ----------------------------------------------------------------------------------

pub const PROPSETID_VIDCAP_VIDEOPROCAMP: Guid = Guid::from_u128(0xc6e13360_30ac_11d0_a18c_00a0c9118956);
pub const PROPSETID_VIDCAP_CAMERACONTROL: Guid = Guid::from_u128(0xc6e13370_30ac_11d0_a18c_00a0c9118956);

pub const KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS: u32 = 0;
pub const KSPROPERTY_VIDEOPROCAMP_CONTRAST: u32 = 1;
pub const KSPROPERTY_VIDEOPROCAMP_HUE: u32 = 2;
pub const KSPROPERTY_VIDEOPROCAMP_SATURATION: u32 = 3;
pub const KSPROPERTY_VIDEOPROCAMP_SHARPNESS: u32 = 4;
pub const KSPROPERTY_VIDEOPROCAMP_GAMMA: u32 = 5;
pub const KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE: u32 = 7;
pub const KSPROPERTY_VIDEOPROCAMP_BACKLIGHT_COMPENSATION: u32 = 8;
pub const KSPROPERTY_VIDEOPROCAMP_GAIN: u32 = 9;
pub const KSPROPERTY_VIDEOPROCAMP_POWERLINE_FREQUENCY: u32 = 13;

pub const KSPROPERTY_CAMERACONTROL_PAN: u32 = 0;
pub const KSPROPERTY_CAMERACONTROL_TILT: u32 = 1;
pub const KSPROPERTY_CAMERACONTROL_ROLL: u32 = 2;
pub const KSPROPERTY_CAMERACONTROL_ZOOM: u32 = 3;
pub const KSPROPERTY_CAMERACONTROL_EXPOSURE: u32 = 4;
pub const KSPROPERTY_CAMERACONTROL_FOCUS: u32 = 6;
pub const KSPROPERTY_CAMERACONTROL_PANTILT: u32 = 9;

/// `KSPROPERTY_CAMERACONTROL_FLAGS_*` and `KSPROPERTY_VIDEOPROCAMP_FLAGS_*` share these values.
pub const FLAGS_AUTO: u32 = 1;
pub const FLAGS_MANUAL: u32 = 2;

// --- usbioctl.h / usbiodef.h --------------------------------------------------------------------

/// `CTL_CODE(FILE_DEVICE_USB = 0x22, USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION = 260, METHOD_BUFFERED, FILE_ANY_ACCESS)`.
pub const IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION: u32 = 0x0022_0410;
pub const GUID_DEVINTERFACE_USB_HUB: Guid = Guid::from_u128(0xf18a0e88_c30c_11d0_8815_00a0c906bed8);
pub const USB_CONFIGURATION_DESCRIPTOR_TYPE: u8 = 2;
/// `sizeof(USB_DESCRIPTOR_REQUEST)` without its flexible `Data` member (the struct is `pshpack1`).
pub const USB_DESCRIPTOR_REQUEST_HEADER: usize = 12;

// --- sizes --------------------------------------------------------------------------------------

pub const KSPROPERTY_SIZE: usize = 24;
pub const KSP_NODE_SIZE: usize = 32;
/// `KSPROPERTY_CAMERACONTROL_S`, `_S2` and `KSPROPERTY_VIDEOPROCAMP_S` are all 40 bytes.
pub const CONTROL_SIZE: usize = 40;
pub const DESCRIPTION_SIZE: usize = 40;
pub const MEMBERSHEADER_SIZE: usize = 16;

fn put_u32(buf: &mut [u8], at: usize, v: u32) {
    buf[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn get_u32(buf: &[u8], at: usize) -> Option<u32> {
    buf.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn get_i32(buf: &[u8], at: usize) -> Option<i32> {
    get_u32(buf, at).map(|v| v as i32)
}

/// A filter-level `KSPROPERTY`.
pub fn property(set: &Guid, id: u32, flags: u32) -> [u8; KSPROPERTY_SIZE] {
    let mut b = [0u8; KSPROPERTY_SIZE];
    b[0..16].copy_from_slice(&set.to_bytes());
    put_u32(&mut b, 16, id);
    put_u32(&mut b, 20, flags);
    b
}

/// A `KSP_NODE`. `KSPROPERTY_TYPE_TOPOLOGY` is added here so a node request can never be sent without it.
pub fn node_property(set: &Guid, id: u32, flags: u32, node: u32) -> [u8; KSP_NODE_SIZE] {
    let mut b = [0u8; KSP_NODE_SIZE];
    b[0..KSPROPERTY_SIZE].copy_from_slice(&property(set, id, flags | KSPROPERTY_TYPE_TOPOLOGY));
    put_u32(&mut b, 24, node);
    b
}

/// Value fields of `KSPROPERTY_CAMERACONTROL_S` / `KSPROPERTY_VIDEOPROCAMP_S` (and `_S2` when `value2` is used).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ControlValue {
    pub value: i32,
    pub flags: u32,
    pub capabilities: u32,
    /// `Value2` of the `_S2` form (tilt, for `KSPROPERTY_CAMERACONTROL_PANTILT`); the padding otherwise.
    pub value2: i32,
}

impl ControlValue {
    pub fn is_auto(&self) -> bool {
        self.flags & FLAGS_AUTO != 0
    }
}

/// A filter-level `KSPROPERTY_CAMERACONTROL_S[2]` / `KSPROPERTY_VIDEOPROCAMP_S`.
pub fn control(set: &Guid, id: u32, request_flags: u32, v: ControlValue) -> [u8; CONTROL_SIZE] {
    let mut b = [0u8; CONTROL_SIZE];
    b[0..KSPROPERTY_SIZE].copy_from_slice(&property(set, id, request_flags));
    put_u32(&mut b, 24, v.value as u32);
    put_u32(&mut b, 28, v.flags);
    put_u32(&mut b, 32, v.capabilities);
    put_u32(&mut b, 36, v.value2 as u32);
    b
}

/// Reads the value fields back out of a returned control struct. 36 bytes are enough for the `_S` form
/// (a driver may report the unpadded size).
pub fn parse_control(buf: &[u8]) -> Option<ControlValue> {
    Some(ControlValue {
        value: get_i32(buf, 24)?,
        flags: get_u32(buf, 28)?,
        capabilities: get_u32(buf, 32)?,
        value2: get_i32(buf, 36).unwrap_or(0),
    })
}

/// `DescriptionSize` of a `KSPROPERTY_DESCRIPTION`: the buffer a full BASICSUPPORT / DEFAULTVALUES reply needs.
pub fn description_size(buf: &[u8]) -> Option<usize> {
    get_u32(buf, 4).map(|v| v as usize)
}

/// `AccessFlags` of a BASICSUPPORT reply (the 4-byte form or the head of a `KSPROPERTY_DESCRIPTION`).
pub fn access_flags(buf: &[u8]) -> Option<u32> {
    get_u32(buf, 0)
}

/// What a BASICSUPPORT reply says about a LONG-valued property.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BasicSupport {
    pub access: u32,
    pub min: Option<i32>,
    pub max: Option<i32>,
    pub step: Option<u32>,
    pub default: Option<i32>,
}

/// Parses `KSPROPERTY_DESCRIPTION` + member lists for a LONG property.
///
/// Members are told apart by size, not only by flag, because the docs disagree with themselves: a
/// `KSPROPERTY_MEMBER_RANGES` list should hold 8-byte `KSPROPERTY_BOUNDS_LONG`, a `STEPPEDRANGES` list
/// 16-byte `KSPROPERTY_STEPPING_LONG`, yet usbvideo.sys is documented to answer RANGES only while still
/// reporting a step through `IAMCameraControl::GetRange`. 16 bytes is read as stepping, 8 as bounds.
pub fn parse_basic_support(buf: &[u8]) -> Option<BasicSupport> {
    let mut out = BasicSupport { access: get_u32(buf, 0)?, ..Default::default() };
    let Some(lists) = get_u32(buf, 32) else { return Some(out) };
    let mut at = DESCRIPTION_SIZE;
    for _ in 0..lists {
        // A member list that would start past the reply ends the walk (and keeps `at + 12` from overflowing).
        if at >= buf.len() {
            break;
        }
        let (Some(kind), Some(size), Some(count), Some(flags)) =
            (get_u32(buf, at), get_u32(buf, at + 4), get_u32(buf, at + 8), get_u32(buf, at + 12))
        else {
            break;
        };
        let (size, count) = (size as usize, count as usize);
        let data = at + MEMBERSHEADER_SIZE;
        if count > 0 {
            match kind {
                KSPROPERTY_MEMBER_RANGES | KSPROPERTY_MEMBER_STEPPEDRANGES if size == 16 => {
                    out.step = get_u32(buf, data);
                    out.min = get_i32(buf, data + 8);
                    out.max = get_i32(buf, data + 12);
                }
                KSPROPERTY_MEMBER_RANGES | KSPROPERTY_MEMBER_STEPPEDRANGES if size == 8 => {
                    out.min = get_i32(buf, data);
                    out.max = get_i32(buf, data + 4);
                }
                KSPROPERTY_MEMBER_VALUES if flags & KSPROPERTY_MEMBER_FLAG_DEFAULT != 0 && size == 4 => {
                    out.default = get_i32(buf, data);
                }
                _ => {}
            }
        }
        at = data.checked_add(size.checked_mul(count)?)?;
    }
    Some(out)
}

/// Step / min / max of an extension-unit control from a node BASICSUPPORT reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XuRange {
    pub step: Vec<u8>,
    pub min: Vec<u8>,
    pub max: Vec<u8>,
}

/// usbvideo.sys packs an XU range as `step | min | max`, each `len` bytes, right after the description
/// and one members header. Microsoft does not document this layout; it is what librealsense's Media
/// Foundation backend reads in production (`src/mf/mf-uvc.cpp`, `get_xu_range`).
pub fn parse_xu_range(buf: &[u8], len: usize) -> Option<XuRange> {
    let at = DESCRIPTION_SIZE + MEMBERSHEADER_SIZE;
    if len == 0 {
        return None;
    }
    let all = buf.get(at..at.checked_add(len.checked_mul(3)?)?)?;
    Some(XuRange { step: all[..len].to_vec(), min: all[len..2 * len].to_vec(), max: all[2 * len..].to_vec() })
}

/// Default of an extension-unit control from a node DEFAULTVALUES reply (same framing as [`parse_xu_range`]).
pub fn parse_xu_default(buf: &[u8], len: usize) -> Option<Vec<u8>> {
    let at = DESCRIPTION_SIZE + MEMBERSHEADER_SIZE;
    if len == 0 {
        return None;
    }
    buf.get(at..at.checked_add(len)?).map(<[u8]>::to_vec)
}

/// Node types from a `KSPROPERTY_TOPOLOGY_NODES` reply (`KSMULTIPLE_ITEM` followed by `Count` GUIDs).
/// The index in the returned list is the KS node ID.
pub fn parse_node_types(buf: &[u8]) -> Option<Vec<Guid>> {
    let count = get_u32(buf, 4)? as usize;
    let body = buf.get(8..8usize.checked_add(count.checked_mul(16)?)?)?;
    Some(body.as_chunks::<16>().0.iter().filter_map(|g| Guid::from_bytes(g)).collect())
}

/// Input (and output) buffer for `IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION`: a packed
/// `USB_DESCRIPTOR_REQUEST { ULONG ConnectionIndex; { UCHAR bmRequest; UCHAR bRequest; USHORT wValue;
/// USHORT wIndex; USHORT wLength; } SetupPacket; UCHAR Data[]; }` with room for `len` descriptor bytes.
/// `bmRequest` / `bRequest` stay zero: the hub driver fills them in (as USBView does).
pub fn descriptor_request(port: u32, descriptor_type: u8, index: u8, len: u16) -> Vec<u8> {
    let mut b = vec![0u8; USB_DESCRIPTOR_REQUEST_HEADER + len as usize];
    put_u32(&mut b, 0, port);
    b[6..8].copy_from_slice(&(((descriptor_type as u16) << 8) | index as u16).to_le_bytes());
    b[10..12].copy_from_slice(&len.to_le_bytes());
    b
}

/// `HRESULT_FROM_WIN32` for a nonzero Win32 error code.
pub const fn hresult_from_win32(code: u32) -> u32 {
    0x8007_0000 | (code & 0xFFFF)
}

/// `ERROR_MORE_DATA`: the output buffer was too small; `BytesReturned` holds the size needed.
pub const E_MORE_DATA: u32 = hresult_from_win32(234);

/// HRESULTs that mean the camera (or its device node) is no longer there.
///
/// `ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND` are what `CreateFile` returns for a device interface
/// path whose device was unplugged; they cannot come back from a property request on an open handle.
pub fn is_gone(hresult: u32) -> bool {
    const GONE: [u32; 6] = [
        2,    // ERROR_FILE_NOT_FOUND
        3,    // ERROR_PATH_NOT_FOUND
        55,   // ERROR_DEV_NOT_EXIST
        433,  // ERROR_NO_SUCH_DEVICE
        1167, // ERROR_DEVICE_NOT_CONNECTED
        1617, // ERROR_DEVICE_REMOVED
    ];
    GONE.iter().any(|c| hresult == hresult_from_win32(*c))
}

#[cfg(test)]
mod tests {
    use super::*;

    const INSTA_XU: &str = "faf1672d-b71b-4793-8c91-7b1c9b7f95f8";

    #[test]
    fn guid_string_round_trips_and_matches_the_uvc_wire_bytes() {
        let g = Guid::parse(INSTA_XU).unwrap();
        assert_eq!(g.to_string(), INSTA_XU);
        assert_eq!(Guid::parse("{FAF1672D-B71B-4793-8C91-7B1C9B7F95F8}"), Some(g));
        // guidExtensionCode as it appears in the descriptor: first three fields little-endian.
        let wire = [0x2d, 0x67, 0xf1, 0xfa, 0x1b, 0xb7, 0x93, 0x47, 0x8c, 0x91, 0x7b, 0x1c, 0x9b, 0x7f, 0x95, 0xf8];
        assert_eq!(g.to_bytes(), wire);
        assert_eq!(Guid::from_bytes(&wire), Some(g));
        assert_eq!(Guid::from_u128(g.to_u128()), g);
    }

    #[test]
    fn guid_parse_rejects_malformed_input() {
        for bad in ["", "faf1672d", "faf1672d-b71b-4793-8c91-7b1c9b7f95f", "faf1672d-b71b-4793-8c917b1c9b7f95f8", "zaf1672d-b71b-4793-8c91-7b1c9b7f95f8", "+af1672d-b71b-4793-8c91-7b1c9b7f95f8"] {
            assert_eq!(Guid::parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn ioctl_codes_match_ctl_code() {
        let ctl = |dev: u32, func: u32, method: u32, access: u32| (dev << 16) | (access << 14) | (func << 2) | method;
        assert_eq!(IOCTL_KS_PROPERTY, ctl(0x2F, 0, 3, 0));
        assert_eq!(IOCTL_USB_GET_DESCRIPTOR_FROM_NODE_CONNECTION, ctl(0x22, 260, 0, 0));
    }

    #[test]
    fn ksp_node_layout() {
        let g = Guid::parse(INSTA_XU).unwrap();
        let b = node_property(&g, 30, KSPROPERTY_TYPE_GET, 4);
        assert_eq!(b.len(), 32);
        assert_eq!(&b[0..16], &g.to_bytes());
        assert_eq!(&b[16..20], &30u32.to_le_bytes()); // Id = selector
        assert_eq!(&b[20..24], &0x1000_0001u32.to_le_bytes()); // GET | TOPOLOGY
        assert_eq!(&b[24..28], &4u32.to_le_bytes()); // NodeId
        assert_eq!(&b[28..32], &[0; 4]); // Reserved
    }

    #[test]
    fn control_struct_layout_round_trips() {
        let v = ControlValue { value: -6, flags: FLAGS_MANUAL, capabilities: 3, value2: 7 };
        let b = control(&PROPSETID_VIDCAP_CAMERACONTROL, KSPROPERTY_CAMERACONTROL_EXPOSURE, KSPROPERTY_TYPE_SET, v);
        assert_eq!(b.len(), 40);
        assert_eq!(&b[0..16], &PROPSETID_VIDCAP_CAMERACONTROL.to_bytes());
        assert_eq!(&b[16..20], &4u32.to_le_bytes());
        assert_eq!(&b[20..24], &2u32.to_le_bytes());
        assert_eq!(&b[24..28], &(-6i32).to_le_bytes());
        assert_eq!(parse_control(&b), Some(v));
        // The unpadded 36-byte _S form still parses.
        assert_eq!(parse_control(&b[..36]), Some(ControlValue { value2: 0, ..v }));
        assert_eq!(parse_control(&b[..35]), None);
    }

    fn description(access: u32, lists: u32, total: u32) -> Vec<u8> {
        let mut b = vec![0u8; DESCRIPTION_SIZE];
        put_u32(&mut b, 0, access);
        put_u32(&mut b, 4, total);
        put_u32(&mut b, 32, lists);
        b
    }

    fn header(kind: u32, size: u32, count: u32, flags: u32) -> Vec<u8> {
        [kind, size, count, flags].iter().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[test]
    fn basic_support_with_stepping_and_default() {
        let mut b = description(3, 2, 40 + 16 + 16 + 16 + 4);
        b.extend(header(KSPROPERTY_MEMBER_RANGES, 16, 1, 0));
        b.extend([1u32.to_le_bytes(), 0u32.to_le_bytes(), (-11i32).to_le_bytes(), (-2i32).to_le_bytes()].concat());
        b.extend(header(KSPROPERTY_MEMBER_VALUES, 4, 1, KSPROPERTY_MEMBER_FLAG_DEFAULT));
        b.extend((-5i32).to_le_bytes());
        assert_eq!(description_size(&b), Some(92));
        assert_eq!(
            parse_basic_support(&b),
            Some(BasicSupport { access: 3, min: Some(-11), max: Some(-2), step: Some(1), default: Some(-5) })
        );
    }

    #[test]
    fn basic_support_with_bounds_only_and_truncation() {
        let mut b = description(1, 1, 0);
        b.extend(header(KSPROPERTY_MEMBER_RANGES, 8, 1, 0));
        b.extend([0i32.to_le_bytes(), 255i32.to_le_bytes()].concat());
        let full = parse_basic_support(&b).unwrap();
        assert_eq!((full.min, full.max, full.step, full.default), (Some(0), Some(255), None, None));
        // A description alone, or a 4-byte access-flags reply, still yields the access bits.
        assert_eq!(parse_basic_support(&b[..40]).unwrap().access, 1);
        assert_eq!(parse_basic_support(&b[..4]), Some(BasicSupport { access: 1, ..Default::default() }));
        assert_eq!(parse_basic_support(&b[..3]), None);
    }

    #[test]
    fn xu_range_and_default_framing() {
        let mut b = description(3, 1, 0);
        b.extend(header(KSPROPERTY_MEMBER_RANGES, 2, 3, 0));
        b.extend([1, 0, 0xd4, 0xfe, 0x2c, 0x01]); // step 1, min -300, max 300 (i16le)
        assert_eq!(parse_xu_range(&b, 2), Some(XuRange { step: vec![1, 0], min: vec![0xd4, 0xfe], max: vec![0x2c, 0x01] }));
        assert_eq!(parse_xu_range(&b, 3), None);
        assert_eq!(parse_xu_range(&b, 0), None);
        assert_eq!(parse_xu_default(&b, 2), Some(vec![1, 0]));
    }

    #[test]
    fn node_types_list() {
        let mut b = Vec::new();
        b.extend((8u32 + 32).to_le_bytes());
        b.extend(2u32.to_le_bytes());
        b.extend(PROPSETID_VIDCAP_CAMERACONTROL.to_bytes());
        b.extend(KSNODETYPE_DEV_SPECIFIC.to_bytes());
        assert_eq!(parse_node_types(&b), Some(vec![PROPSETID_VIDCAP_CAMERACONTROL, KSNODETYPE_DEV_SPECIFIC]));
        assert_eq!(parse_node_types(&b[..30]), None); // count says 2, only 1 present
    }

    #[test]
    fn usb_descriptor_request_layout() {
        let b = descriptor_request(3, USB_CONFIGURATION_DESCRIPTOR_TYPE, 0, 9);
        assert_eq!(b.len(), 12 + 9);
        assert_eq!(&b[0..4], &3u32.to_le_bytes()); // ConnectionIndex = hub port
        assert_eq!(&b[4..6], &[0, 0]); // bmRequest, bRequest: filled by the hub driver
        assert_eq!(&b[6..8], &0x0200u16.to_le_bytes()); // wValue = type << 8 | index
        assert_eq!(&b[8..10], &[0, 0]); // wIndex
        assert_eq!(&b[10..12], &9u16.to_le_bytes()); // wLength
    }

    #[test]
    fn gone_and_more_data_hresults() {
        assert_eq!(E_MORE_DATA, 0x8007_00EA);
        assert!(is_gone(0x8007_048F)); // ERROR_DEVICE_NOT_CONNECTED
        assert!(is_gone(0x8007_0002));
        assert!(!is_gone(0x8007_001F)); // ERROR_GEN_FAILURE: a STALL, the device is still there
        assert!(!is_gone(E_MORE_DATA));
    }

    #[test]
    fn hostile_sizes_do_not_overflow() {
        // A member list whose size * count, or data offset + that, overflows usize.
        let mut b = vec![0u8; DESCRIPTION_SIZE];
        b[32..36].copy_from_slice(&2u32.to_le_bytes());
        for v in [KSPROPERTY_MEMBER_VALUES, u32::MAX, u32::MAX, 0] {
            b.extend(v.to_le_bytes());
        }
        let r = std::panic::catch_unwind(|| parse_basic_support(&b));
        assert!(matches!(r, Ok(None) | Ok(Some(_))), "no panic");
        assert_eq!(parse_xu_range(&[0u8; 128], usize::MAX), None);
        assert_eq!(parse_xu_range(&[0u8; 128], usize::MAX / 2), None);
        assert_eq!(parse_xu_default(&[0u8; 128], usize::MAX), None);
        assert_eq!(get_u32(&[0u8; 8], usize::MAX - 1), None);
    }
}
