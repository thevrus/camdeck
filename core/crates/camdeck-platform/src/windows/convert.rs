//! How each standard control (by its stable `id`) maps onto a Kernel Streaming property, and the unit
//! conversions that make Windows values equal the UVC values macOS reads off the wire. Pure.
//!
//! usbvideo.sys does not pass CT/PU selectors through; it exposes them as `PROPSETID_VIDCAP_CAMERACONTROL`
//! and `PROPSETID_VIDCAP_VIDEOPROCAMP` and converts some units on the way:
//!
//! | id          | KS property                         | KS unit → UVC unit                                   |
//! |-------------|-------------------------------------|------------------------------------------------------|
//! | exposure    | CAMERACONTROL_EXPOSURE              | log2 seconds → 100 µs: `round(2^n * 10000)` [1]      |
//! | ae-mode     | CAMERACONTROL_EXPOSURE `Flags`      | AUTO → 2 (auto), MANUAL → 1 (manual)                 |
//! | focus       | CAMERACONTROL_FOCUS                 | millimetres, 1:1 [2]                                 |
//! | focus-auto  | CAMERACONTROL_FOCUS `Flags`         | AUTO → 1, MANUAL → 0                                 |
//! | zoom        | CAMERACONTROL_ZOOM                  | 1:1 (both are the device's focal-length units) [3]   |
//! | pantilt     | CAMERACONTROL_PANTILT, else PAN+TILT| arc-seconds 1:1 [4]; PAN / TILT are degrees × 3600 [5]|
//! | roll        | CAMERACONTROL_ROLL                  | degrees, 1:1 (UVC roll is in degrees too)            |
//! | wb-temp     | VIDEOPROCAMP_WHITEBALANCE           | kelvin, 1:1                                          |
//! | wb-auto     | VIDEOPROCAMP_WHITEBALANCE `Flags`   | AUTO → 1, MANUAL → 0                                 |
//! | powerline   | VIDEOPROCAMP_POWERLINE_FREQUENCY    | 0 off, 1 50 Hz, 2 60 Hz, (3 auto) 1:1                |
//! | the rest    | VIDEOPROCAMP_*                      | device units, 1:1                                    |
//!
//! [1] <https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/ksproperty-cameracontrol-exposure>
//! [2] <https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/ksproperty-cameracontrol-focus>
//! [3] <https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/ksproperty-cameracontrol-zoom>
//! [4] <https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/ksproperty-cameracontrol-pantilt>
//! [5] <https://learn.microsoft.com/en-us/windows-hardware/drivers/stream/ksproperty-cameracontrol-pan>
//!
//! Exposure is lossy: KS can only express whole stops, so a camera sitting at 1/30 s (UVC 333) reads back
//! as 2^-5 s (UVC 313) and a write of 333 lands on 313. PAN / TILT are lossy to one degree.

use super::ks;
use camdeck_core::control::UnitKind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PropSet {
    Camera,
    ProcAmp,
}

impl PropSet {
    pub fn guid(self) -> &'static ks::Guid {
        match self {
            PropSet::Camera => &ks::PROPSETID_VIDCAP_CAMERACONTROL,
            PropSet::ProcAmp => &ks::PROPSETID_VIDCAP_VIDEOPROCAMP,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scale {
    Identity,
    /// KS log2 seconds ↔ UVC 100 µs units.
    Exposure,
}

impl Scale {
    pub fn to_uvc(self, ks_value: i32) -> i64 {
        match self {
            Scale::Identity => ks_value as i64,
            Scale::Exposure => exposure_to_uvc(ks_value),
        }
    }

    pub fn from_uvc(self, uvc: i64) -> i32 {
        match self {
            Scale::Identity => clamp_i32(uvc),
            Scale::Exposure => exposure_from_uvc(uvc),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoStyle {
    /// UVC boolean: 1 = auto.
    Toggle,
    /// UVC CT_AE_MODE bitmap: 1 manual, 2 auto, 4 shutter priority, 8 aperture priority.
    AeMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The property's `Value`. `auto_paired`: an auto toggle lives in this property's `Flags`, so a write
    /// must carry the current auto/manual flag instead of forcing manual.
    Value { set: PropSet, id: u32, scale: Scale, auto_paired: bool },
    /// The AUTO / MANUAL bit in the `Flags` of the paired value property.
    Auto { set: PropSet, id: u32, style: AutoStyle },
    PanTilt,
}

/// One row per `UVCControl.all` entry in `Sources/UVCKit/UVCControl.swift`; `unit` and `bit` repeat that
/// table so a topology can be probed from KS when the USB descriptor is unreadable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mapping {
    pub id: &'static str,
    pub unit: UnitKind,
    pub bit: u32,
    pub kind: Kind,
}

const fn value(id: &'static str, unit: UnitKind, bit: u32, set: PropSet, prop: u32) -> Mapping {
    Mapping { id, unit, bit, kind: Kind::Value { set, id: prop, scale: Scale::Identity, auto_paired: false } }
}

use PropSet::{Camera, ProcAmp};
use UnitKind::{CameraTerminal as CT, ProcessingUnit as PU};

pub const MAPPINGS: [Mapping; 18] = [
    Mapping { id: "ae-mode", unit: CT, bit: 1, kind: Kind::Auto { set: Camera, id: ks::KSPROPERTY_CAMERACONTROL_EXPOSURE, style: AutoStyle::AeMode } },
    Mapping { id: "exposure", unit: CT, bit: 3, kind: Kind::Value { set: Camera, id: ks::KSPROPERTY_CAMERACONTROL_EXPOSURE, scale: Scale::Exposure, auto_paired: true } },
    Mapping { id: "focus-auto", unit: CT, bit: 17, kind: Kind::Auto { set: Camera, id: ks::KSPROPERTY_CAMERACONTROL_FOCUS, style: AutoStyle::Toggle } },
    Mapping { id: "focus", unit: CT, bit: 5, kind: Kind::Value { set: Camera, id: ks::KSPROPERTY_CAMERACONTROL_FOCUS, scale: Scale::Identity, auto_paired: true } },
    value("zoom", CT, 9, Camera, ks::KSPROPERTY_CAMERACONTROL_ZOOM),
    Mapping { id: "pantilt", unit: CT, bit: 11, kind: Kind::PanTilt },
    value("roll", CT, 13, Camera, ks::KSPROPERTY_CAMERACONTROL_ROLL),
    value("brightness", PU, 0, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_BRIGHTNESS),
    value("contrast", PU, 1, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_CONTRAST),
    value("hue", PU, 2, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_HUE),
    value("saturation", PU, 3, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_SATURATION),
    value("sharpness", PU, 4, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_SHARPNESS),
    value("gamma", PU, 5, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_GAMMA),
    Mapping { id: "wb-auto", unit: PU, bit: 12, kind: Kind::Auto { set: ProcAmp, id: ks::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE, style: AutoStyle::Toggle } },
    Mapping { id: "wb-temp", unit: PU, bit: 6, kind: Kind::Value { set: ProcAmp, id: ks::KSPROPERTY_VIDEOPROCAMP_WHITEBALANCE, scale: Scale::Identity, auto_paired: true } },
    value("backlight", PU, 8, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_BACKLIGHT_COMPENSATION),
    value("gain", PU, 9, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_GAIN),
    value("powerline", PU, 10, ProcAmp, ks::KSPROPERTY_VIDEOPROCAMP_POWERLINE_FREQUENCY),
];

pub fn lookup(id: &str) -> Option<&'static Mapping> {
    MAPPINGS.iter().find(|m| m.id == id)
}

pub fn clamp_i32(v: i64) -> i32 {
    v.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

/// UVC `CT_EXPOSURE_TIME_ABSOLUTE` counts 100 µs, so one second is 10 000.
const UVC_EXPOSURE_PER_SECOND: f64 = 10_000.0;

/// KS exposure (`2^n` seconds) → UVC 100 µs units, never below the UVC minimum of 1.
pub fn exposure_to_uvc(log2_seconds: i32) -> i64 {
    let n = log2_seconds.clamp(-31, 17);
    ((2f64.powi(n) * UVC_EXPOSURE_PER_SECOND).round() as i64).max(1)
}

/// UVC 100 µs units → the nearest KS stop (rounded in log space, as usbvideo.sys has to).
pub fn exposure_from_uvc(units: i64) -> i32 {
    let seconds = units.max(1) as f64 / UVC_EXPOSURE_PER_SECOND;
    seconds.log2().round() as i32
}

pub const ARC_SECONDS_PER_DEGREE: i64 = 3600;

/// KS PAN / TILT degrees → UVC arc-seconds.
pub fn degrees_to_arc_seconds(degrees: i32) -> i64 {
    degrees as i64 * ARC_SECONDS_PER_DEGREE
}

/// UVC arc-seconds → the nearest whole KS degree.
pub fn arc_seconds_to_degrees(arc_seconds: i64) -> i32 {
    let half = ARC_SECONDS_PER_DEGREE / 2;
    let rounded = if arc_seconds >= 0 { arc_seconds + half } else { arc_seconds - half } / ARC_SECONDS_PER_DEGREE;
    clamp_i32(rounded)
}

pub const AE_MANUAL: i64 = 1;
pub const AE_AUTO: i64 = 2;

/// Same rule as `UVCControl.isAutoExposure`: auto (2) or aperture priority (8) means the camera drives
/// exposure time. Shutter priority (4) keeps exposure time manual, so it maps to the MANUAL flag.
pub fn ae_mode_is_auto(mode: i64) -> bool {
    mode & 0x0A != 0
}

/// KS cannot tell auto (2) from aperture priority (8); AUTO always reads as 2.
pub fn ae_mode_from_flags(flags: u32) -> i64 {
    if flags & ks::FLAGS_AUTO != 0 { AE_AUTO } else { AE_MANUAL }
}

/// The GET_RES answer for ae-mode (bitmap of supported modes) from the property's `Capabilities`.
/// Reported as manual | auto so that the app, which picks 8 only when RES has bit 3, writes the same 2 it
/// will read back.
pub fn ae_modes_from_capabilities(capabilities: u32) -> i64 {
    let manual = if capabilities & ks::FLAGS_MANUAL != 0 { AE_MANUAL } else { 0 };
    let auto = if capabilities & ks::FLAGS_AUTO != 0 { AE_AUTO } else { 0 };
    manual | auto
}

/// A UVC GET_INFO byte from KS facts: D0 GET, D1 SET, D2 "disabled due to automatic mode".
pub fn info_byte(access_flags: u32, auto_now: bool) -> u8 {
    let get = (access_flags & ks::KSPROPERTY_TYPE_GET != 0) as u8;
    let set = ((access_flags & ks::KSPROPERTY_TYPE_SET != 0) as u8) << 1;
    get | set | ((auto_now as u8) << 2)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (id, unit, bmControls bit) copied from `UVCControl.all` in Sources/UVCKit/UVCControl.swift.
    const SWIFT_TABLE: [(&str, UnitKind, u32); 18] = [
        ("ae-mode", CT, 1),
        ("exposure", CT, 3),
        ("focus-auto", CT, 17),
        ("focus", CT, 5),
        ("zoom", CT, 9),
        ("pantilt", CT, 11),
        ("roll", CT, 13),
        ("brightness", PU, 0),
        ("contrast", PU, 1),
        ("hue", PU, 2),
        ("saturation", PU, 3),
        ("sharpness", PU, 4),
        ("gamma", PU, 5),
        ("wb-auto", PU, 12),
        ("wb-temp", PU, 6),
        ("backlight", PU, 8),
        ("gain", PU, 9),
        ("powerline", PU, 10),
    ];

    #[test]
    fn every_swift_control_is_mapped_with_its_unit_and_bit() {
        for (id, unit, bit) in SWIFT_TABLE {
            let m = lookup(id).unwrap_or_else(|| panic!("{id} unmapped"));
            assert_eq!((m.unit, m.bit), (unit, bit), "{id}");
        }
        assert_eq!(MAPPINGS.len(), SWIFT_TABLE.len());
        assert!(lookup("lowlight").is_none());
    }

    #[test]
    fn mappings_agree_with_the_core_control_table() {
        for c in camdeck_core::control::ALL.iter() {
            let m = lookup(c.id).unwrap_or_else(|| panic!("{} unmapped", c.id));
            assert_eq!((m.unit, m.bit), (c.unit, c.bit), "{}", c.id);
            assert_eq!(c.value_count, if m.kind == Kind::PanTilt { 2 } else { 1 }, "{}", c.id);
        }
        assert_eq!(MAPPINGS.len(), camdeck_core::control::ALL.len());
    }

    #[test]
    fn auto_toggles_share_the_property_of_their_value_control() {
        for (auto, manual) in [("ae-mode", "exposure"), ("focus-auto", "focus"), ("wb-auto", "wb-temp")] {
            let (Kind::Auto { set: s1, id: i1, .. }, Kind::Value { set: s2, id: i2, auto_paired, .. }) =
                (lookup(auto).unwrap().kind, lookup(manual).unwrap().kind)
            else {
                panic!("{auto}/{manual} have the wrong kinds");
            };
            assert_eq!((s1, i1), (s2, i2));
            assert!(auto_paired);
        }
    }

    #[test]
    fn exposure_matches_the_microsoft_table() {
        // KSPROPERTY_CAMERACONTROL_EXPOSURE docs: -7 → 1/128 s … 0 → 1 s, 1 → 2 s; UVC counts 100 µs.
        for (ks_value, uvc) in [(-7, 78), (-6, 156), (-5, 313), (-4, 625), (-3, 1250), (-2, 2500), (-1, 5000), (0, 10_000), (1, 20_000)] {
            assert_eq!(exposure_to_uvc(ks_value), uvc, "2^{ks_value} s");
            assert_eq!(exposure_from_uvc(uvc), ks_value, "{uvc} units");
        }
    }

    #[test]
    fn exposure_rounds_to_the_nearest_stop_and_stays_in_range() {
        assert_eq!(exposure_from_uvc(333), -5); // 1/30 s → 1/32 s
        assert_eq!(exposure_from_uvc(100), -7); // 1/100 s → 1/128 s
        assert_eq!(exposure_from_uvc(166), -6); // 1/60 s → 1/64 s
        assert_eq!(exposure_from_uvc(1), -13);
        assert_eq!(exposure_from_uvc(0), -13); // below the UVC minimum
        assert_eq!(exposure_from_uvc(-50), -13);
        assert_eq!(exposure_to_uvc(-13), 1);
        assert_eq!(exposure_to_uvc(-40), 1); // never 0
        assert!(exposure_to_uvc(i32::MAX) > 0);
    }

    #[test]
    fn pan_tilt_degrees_and_arc_seconds() {
        assert_eq!(degrees_to_arc_seconds(-10), -36_000);
        assert_eq!(degrees_to_arc_seconds(180), 648_000);
        assert_eq!(arc_seconds_to_degrees(36_000), 10);
        assert_eq!(arc_seconds_to_degrees(-36_000), -10);
        assert_eq!(arc_seconds_to_degrees(1_799), 0);
        assert_eq!(arc_seconds_to_degrees(1_800), 1);
        assert_eq!(arc_seconds_to_degrees(-1_800), -1);
        assert_eq!(arc_seconds_to_degrees(-1_799), 0);
    }

    #[test]
    fn ae_mode_mapping() {
        assert!(!ae_mode_is_auto(1));
        assert!(ae_mode_is_auto(2));
        assert!(!ae_mode_is_auto(4));
        assert!(ae_mode_is_auto(8));
        assert_eq!(ae_mode_from_flags(ks::FLAGS_AUTO), 2);
        assert_eq!(ae_mode_from_flags(ks::FLAGS_MANUAL), 1);
        assert_eq!(ae_mode_from_flags(0), 1);
        assert_eq!(ae_modes_from_capabilities(ks::FLAGS_AUTO | ks::FLAGS_MANUAL), 3);
        assert_eq!(ae_modes_from_capabilities(ks::FLAGS_MANUAL), 1);
        assert_eq!(ae_modes_from_capabilities(0), 0);
    }

    #[test]
    fn info_byte_bits() {
        assert_eq!(info_byte(ks::KSPROPERTY_TYPE_GET | ks::KSPROPERTY_TYPE_SET, false), 0x03);
        assert_eq!(info_byte(ks::KSPROPERTY_TYPE_GET, false), 0x01);
        assert_eq!(info_byte(ks::KSPROPERTY_TYPE_GET | ks::KSPROPERTY_TYPE_SET, true), 0x07);
        assert_eq!(info_byte(0, false), 0);
    }

    #[test]
    fn identity_scale_saturates() {
        assert_eq!(Scale::Identity.from_uvc(i64::MAX), i32::MAX);
        assert_eq!(Scale::Identity.from_uvc(-5), -5);
        assert_eq!(Scale::Identity.to_uvc(-5), -5);
        assert_eq!(Scale::Exposure.to_uvc(-5), 313);
        assert_eq!(Scale::Exposure.from_uvc(313), -5);
    }
}
