//! The contract between the platform-neutral core and each OS backend.
//!
//! macOS talks raw USB EP0 class requests (see `Sources/UVCKit/UVCTransport.swift`). Windows and Linux
//! cannot: the OS video driver owns the camera, so a backend speaks one level up:
//! - standard Camera Terminal / Processing Unit controls by meaning ([`StandardControl`]), mapped by the
//!   backend to V4L2 control IDs (Linux) or `PROPSETID_VIDCAP_*` properties (Windows);
//! - extension-unit controls by (unit, selector), which both OSes pass through
//!   (`UVCIOC_CTRL_QUERY` on Linux, `IKsControl::KsProperty` with Set = XU GUID, Id = selector on Windows).
//!
//! Backends never apply the forbidden-selector guard themselves: [`crate::transport::Transport`] wraps every
//! backend and is the only caller. That is enforced, not just documented: every method takes a
//! [`Permit`], which only the transport can create (after the guard, inside the scheduler).
//! A backend that sends more than one OS request in one call must call [`Permit::pace`] before each request
//! after the first, so the rate cap counts wire requests. A backend must not send any request outside these
//! methods (not at construction, not from a public inherent method): [`crate::transport::Transport::backend`]
//! hands out `&B` for diagnostics on that basis.

use crate::control::StandardControl;
use crate::topology::{ExtensionUnit, Topology};
pub use crate::transport::Permit;
use std::fmt;

/// UVC request codes (UVC 1.5, table A-8). `Set` is SET_CUR.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Query {
    Cur,
    Min,
    Max,
    Res,
    Len,
    Info,
    Def,
}

impl Query {
    /// The UVC wire code for GET_* requests.
    pub fn code(self) -> u8 {
        match self {
            Query::Cur => 0x81,
            Query::Min => 0x82,
            Query::Max => 0x83,
            Query::Res => 0x84,
            Query::Len => 0x85,
            Query::Info => 0x86,
            Query::Def => 0x87,
        }
    }
}

#[derive(Debug)]
pub enum BackendError {
    /// The OS call failed; `code` is errno (Linux) or the HRESULT (Windows).
    Io { code: i64, context: String },
    /// The backend cannot express this query on this OS (e.g. GET_RES on Windows).
    Unsupported(String),
    /// The device or its control node went away (unplugged, re-enumerated after a mode switch).
    Gone,
    /// A unit the control needs is not in the device's topology.
    NoUnit(String),
    /// Refused by the forbidden-selector guard before reaching the device.
    Forbidden(String),
    /// The device answered with the wrong number of bytes.
    ShortRead { expected: usize, got: usize },
    /// The caller passed inconsistent arguments (e.g. a transport built for another topology).
    InvalidArgument(String),
}

impl fmt::Display for BackendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BackendError::Io { code, context } => write!(f, "{context}: OS error {code:#x}"),
            BackendError::Unsupported(what) => write!(f, "not supported on this platform: {what}"),
            BackendError::Gone => write!(f, "device is gone"),
            BackendError::NoUnit(what) => write!(f, "unit for {what} not present in descriptor"),
            BackendError::Forbidden(what) => write!(f, "write refused: {what} is on the forbidden list"),
            BackendError::ShortRead { expected, got } => write!(f, "short read: expected {expected} bytes, got {got}"),
            BackendError::InvalidArgument(what) => write!(f, "invalid argument: {what}"),
        }
    }
}

impl std::error::Error for BackendError {}

pub type Result<T> = std::result::Result<T, BackendError>;

/// A camera as the OS reports it, before it is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceInfo {
    pub vendor_id: u16,
    pub product_id: u16,
    pub name: String,
    pub serial_number: Option<String>,
    /// OS handle used to open it again: `/dev/videoN` on Linux, the device interface path on Windows.
    pub path: String,
    /// Parsed VideoControl topology. Unit IDs here are the UVC descriptor's unit IDs.
    pub topology: Topology,
}

/// One opened camera. Implementations must be safe to call from any thread; the transport serializes calls.
pub trait ControlBackend: Send + Sync {
    /// Reads a standard control. Returns one value per packed field (`control.value_count`), in the
    /// control's UVC units (e.g. pan/tilt in arc-seconds, exposure in 100 µs), so results match macOS.
    /// `Query::Len` and `Query::Info` may return `Unsupported`.
    fn standard_get(&self, permit: &Permit<'_>, control: &StandardControl, query: Query) -> Result<Vec<i64>>;

    /// SET_CUR on a standard control, values in UVC units.
    fn standard_set(&self, permit: &Permit<'_>, control: &StandardControl, values: &[i64]) -> Result<()>;

    /// GET_* on an extension-unit selector. `len` is the buffer size (the control's fixed size, or the
    /// answer of a previous `Query::Len`). Returns the bytes received.
    fn xu_get(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, query: Query, len: usize) -> Result<Vec<u8>>;

    /// SET_CUR on an extension-unit selector.
    fn xu_set(&self, permit: &Permit<'_>, unit: &ExtensionUnit, selector: u8, data: &[u8]) -> Result<()>;
}

/// Discovery and opening, one implementation per OS.
pub trait Platform {
    type Backend: ControlBackend;
    /// All connected UVC cameras with a VideoControl interface.
    fn enumerate(&self) -> Result<Vec<DeviceInfo>>;
    /// Opens control access without claiming the stream, so it works while another app is streaming.
    fn open(&self, device: &DeviceInfo) -> Result<Self::Backend>;
}

/// USB link facts, when the OS exposes them; used for the "plugged into USB 2" warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbLink {
    /// bcdUSB from the device descriptor, e.g. 0x0320.
    pub bcd_usb: u16,
    /// Negotiated link speed in Mbit/s (1.5, 12, 480, 5000, 10000, 20000 rounded down).
    pub speed_mbps: u32,
}

impl UsbLink {
    /// A USB 3 device (bcdUSB >= 0x0300) linked below SuperSpeed.
    pub fn is_degraded(&self) -> bool {
        self.bcd_usb >= 0x0300 && self.speed_mbps < 5000
    }
}
