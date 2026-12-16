//! Standard UVC control `id` → V4L2 control IDs, and the value conversions between V4L2 and UVC units.
//!
//! The mapping mirrors the uvcvideo driver's table (`drivers/media/usb/uvc/uvc_ctrl.c`, `uvc_ctrl_mappings[]`).
//! For every control Camdeck uses, the driver passes the UVC value through unchanged (same units: exposure in
//! 100 µs, pan/tilt in arc-seconds, white balance in kelvin, …) with two exceptions:
//! - `ae-mode` is a V4L2 menu (`V4L2_CID_EXPOSURE_AUTO`) whose index differs from the UVC bitmap;
//!   the driver's `exposure_auto_mapping[] = { 2, 1, 4, 8 }` is indexed by the V4L2 menu value
//!   (`V4L2_EXPOSURE_AUTO` 0, `MANUAL` 1, `SHUTTER_PRIORITY` 2, `APERTURE_PRIORITY` 3) and gives the UVC bit.
//! - `roll` (CT_ROLL_ABSOLUTE) has no V4L2 mapping at all, and `UVCIOC_CTRL_QUERY` only reaches extension units,
//!   so it is unreachable on Linux without a privileged `UVCIOC_CTRL_MAP`; it reports `Unsupported`.
//!
//! `powerline` is a V4L2 menu too, but without a `menu_mapping`: menu index == UVC value (0 off, 1 50 Hz,
//! 2 60 Hz, 3 auto), so it is an identity mapping. Booleans (`focus-auto`, `wb-auto`) are 0/1 on both sides.

use camdeck_core::control::StandardControl;

use super::sys::{V4L2_CTRL_FLAG_INACTIVE, V4L2_CTRL_FLAG_READ_ONLY, V4L2_CTRL_FLAG_WRITE_ONLY};

/// V4L2 control IDs (`include/uapi/linux/v4l2-controls.h`).
pub mod cid {
    const BASE: u32 = 0x0098_0900; // V4L2_CTRL_CLASS_USER | 0x900
    const CAMERA_BASE: u32 = 0x009a_0900; // V4L2_CTRL_CLASS_CAMERA | 0x900

    pub const BRIGHTNESS: u32 = BASE;
    pub const CONTRAST: u32 = BASE + 1;
    pub const SATURATION: u32 = BASE + 2;
    pub const HUE: u32 = BASE + 3;
    pub const AUTO_WHITE_BALANCE: u32 = BASE + 12;
    pub const GAMMA: u32 = BASE + 16;
    pub const GAIN: u32 = BASE + 19;
    pub const POWER_LINE_FREQUENCY: u32 = BASE + 24;
    pub const WHITE_BALANCE_TEMPERATURE: u32 = BASE + 26;
    pub const SHARPNESS: u32 = BASE + 27;
    pub const BACKLIGHT_COMPENSATION: u32 = BASE + 28;

    pub const EXPOSURE_AUTO: u32 = CAMERA_BASE + 1;
    pub const EXPOSURE_ABSOLUTE: u32 = CAMERA_BASE + 2;
    pub const PAN_ABSOLUTE: u32 = CAMERA_BASE + 8;
    pub const TILT_ABSOLUTE: u32 = CAMERA_BASE + 9;
    pub const FOCUS_ABSOLUTE: u32 = CAMERA_BASE + 10;
    pub const FOCUS_AUTO: u32 = CAMERA_BASE + 12;
    pub const ZOOM_ABSOLUTE: u32 = CAMERA_BASE + 13;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversion {
    /// V4L2 value == UVC value.
    Identity,
    /// V4L2 `V4L2_CID_EXPOSURE_AUTO` menu index <-> UVC AE-mode bitmap.
    AeMode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct V4l2Mapping {
    /// One CID per packed UVC field, in field order (pan/tilt: PAN_ABSOLUTE then TILT_ABSOLUTE).
    pub cids: &'static [u32],
    pub conversion: Conversion,
}

/// The V4L2 controls behind a standard control `id`, or `None` when the driver exposes no mapping.
pub fn v4l2_mapping(id: &str) -> Option<V4l2Mapping> {
    use Conversion::*;
    let (cids, conversion): (&'static [u32], Conversion) = match id {
        "ae-mode" => (&[cid::EXPOSURE_AUTO], AeMode),
        "exposure" => (&[cid::EXPOSURE_ABSOLUTE], Identity),
        "focus-auto" => (&[cid::FOCUS_AUTO], Identity),
        "focus" => (&[cid::FOCUS_ABSOLUTE], Identity),
        "zoom" => (&[cid::ZOOM_ABSOLUTE], Identity),
        "pantilt" => (&[cid::PAN_ABSOLUTE, cid::TILT_ABSOLUTE], Identity),
        "brightness" => (&[cid::BRIGHTNESS], Identity),
        "contrast" => (&[cid::CONTRAST], Identity),
        "hue" => (&[cid::HUE], Identity),
        "saturation" => (&[cid::SATURATION], Identity),
        "sharpness" => (&[cid::SHARPNESS], Identity),
        "gamma" => (&[cid::GAMMA], Identity),
        "wb-auto" => (&[cid::AUTO_WHITE_BALANCE], Identity),
        "wb-temp" => (&[cid::WHITE_BALANCE_TEMPERATURE], Identity),
        "backlight" => (&[cid::BACKLIGHT_COMPENSATION], Identity),
        "gain" => (&[cid::GAIN], Identity),
        "powerline" => (&[cid::POWER_LINE_FREQUENCY], Identity),
        // "roll": no V4L2 mapping in uvc_ctrl.c; anything unknown is likewise unsupported.
        _ => return None,
    };
    Some(V4l2Mapping { cids, conversion })
}

/// UVC AE-mode bit for each V4L2 `v4l2_exposure_auto_type` index (uvc_ctrl.c `exposure_auto_mapping`).
pub const AE_MODE_UVC_BY_MENU: [i64; 4] = [2, 1, 4, 8];

/// V4L2 menu index -> UVC AE-mode bit (0 auto -> 2, 1 manual -> 1, 2 shutter prio -> 4, 3 aperture prio -> 8).
pub fn ae_mode_to_uvc(menu: i64) -> Option<i64> {
    usize::try_from(menu).ok().and_then(|i| AE_MODE_UVC_BY_MENU.get(i).copied())
}

/// UVC AE-mode bit -> V4L2 menu index. Only single-bit values are valid on SET_CUR.
pub fn ae_mode_from_uvc(uvc: i64) -> Option<i64> {
    AE_MODE_UVC_BY_MENU.iter().position(|&b| b == uvc).map(|i| i as i64)
}

/// The UVC GET_RES answer for AE mode (bitmap of supported modes), rebuilt from the menu indices
/// `VIDIOC_QUERYMENU` accepts. The driver itself derives those entries from the device's GET_RES bitmap.
pub fn ae_mode_res_bitmap(supported_menu_indices: impl IntoIterator<Item = u32>) -> i64 {
    supported_menu_indices.into_iter().filter_map(|i| ae_mode_to_uvc(i64::from(i))).fold(0, |m, b| m | b)
}

/// A UVC GET_INFO byte derived from `VIDIOC_QUERYCTRL` flags (one entry per CID; all must agree to set a bit).
/// The driver sets `WRITE_ONLY` when GET_CUR is unsupported, `READ_ONLY` when SET_CUR is unsupported, and
/// `INACTIVE` when the control's auto master is not in manual (uvc_ctrl.c `__uvc_query_v4l2_ctrl`).
/// So: D0 (GET) and D1 (SET) are exact, D2 (disabled by automatic mode) comes from INACTIVE;
/// D3 autoupdate, D4 asynchronous and D5 are not exposed through V4L2 and are always 0.
pub fn derive_info(flags: &[u32]) -> i64 {
    let any = |f: u32| flags.iter().any(|x| x & f != 0);
    let mut info = 0;
    if !any(V4L2_CTRL_FLAG_WRITE_ONLY) {
        info |= 0x01;
    }
    if !any(V4L2_CTRL_FLAG_READ_ONLY) {
        info |= 0x02;
    }
    if any(V4L2_CTRL_FLAG_INACTIVE) {
        info |= 0x04;
    }
    info
}

/// A V4L2 `__s32` as the UVC value. Unsigned 32-bit UVC fields (exposure) travel through V4L2's `s32`, so a
/// negative value is the same bit pattern above `i32::MAX`.
pub fn from_v4l2(control: &StandardControl, v: i32) -> i64 {
    let field_bytes = control.size / control.value_count.max(1);
    if !control.signed && field_bytes >= 4 { i64::from(v as u32) } else { i64::from(v) }
}

/// A UVC value as the V4L2 `__s32` to send, or `None` if V4L2 cannot carry it (V4L2 INTEGER controls are
/// `s32`, and the driver clamps to the s32 min/max it reports, so values above `i32::MAX` are not expressible).
pub fn to_v4l2(v: i64) -> Option<i32> {
    i32::try_from(v).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use camdeck_core::control::{Group, UnitKind, Widget};

    fn ctl(id: &'static str, size: usize, count: usize, signed: bool) -> StandardControl {
        StandardControl {
            id,
            name: id,
            unit: UnitKind::CameraTerminal,
            selector: 0,
            size,
            value_count: count,
            signed,
            bit: 0,
            widget: Widget::Slider,
            group: Group::Image,
        }
    }

    /// Every standard control id in `Sources/UVCKit/UVCControl.swift`.
    const ALL_IDS: [&str; 18] = [
        "ae-mode",
        "exposure",
        "focus-auto",
        "focus",
        "zoom",
        "pantilt",
        "roll",
        "brightness",
        "contrast",
        "hue",
        "saturation",
        "sharpness",
        "gamma",
        "wb-auto",
        "wb-temp",
        "backlight",
        "gain",
        "powerline",
    ];

    #[test]
    fn every_swift_control_but_roll_is_mapped() {
        for id in ALL_IDS {
            assert_eq!(v4l2_mapping(id).is_some(), id != "roll", "{id}");
        }
    }

    #[test]
    fn known_cid_values() {
        assert_eq!(cid::BRIGHTNESS, 0x0098_0900);
        assert_eq!(cid::POWER_LINE_FREQUENCY, 0x0098_0918);
        assert_eq!(cid::EXPOSURE_AUTO, 0x009a_0901);
        assert_eq!(cid::EXPOSURE_ABSOLUTE, 0x009a_0902);
        assert_eq!(cid::ZOOM_ABSOLUTE, 0x009a_090d);
    }

    #[test]
    fn pantilt_maps_pan_then_tilt() {
        let m = v4l2_mapping("pantilt").unwrap();
        assert_eq!(m.cids, &[cid::PAN_ABSOLUTE, cid::TILT_ABSOLUTE]);
        assert_eq!(m.conversion, Conversion::Identity);
        assert_eq!(v4l2_mapping("ae-mode").unwrap().conversion, Conversion::AeMode);
    }

    #[test]
    fn ae_mode_converts_both_ways() {
        let pairs = [(0, 2), (1, 1), (2, 4), (3, 8)];
        for (menu, uvc) in pairs {
            assert_eq!(ae_mode_to_uvc(menu), Some(uvc));
            assert_eq!(ae_mode_from_uvc(uvc), Some(menu));
        }
        assert_eq!(ae_mode_to_uvc(4), None);
        assert_eq!(ae_mode_to_uvc(-1), None);
        assert_eq!(ae_mode_from_uvc(0), None);
        assert_eq!(ae_mode_from_uvc(3), None);
        assert_eq!(ae_mode_from_uvc(16), None);
    }

    #[test]
    fn ae_mode_res_rebuilds_bitmap() {
        // A webcam with manual + aperture priority (the common pair) exposes menu indices 1 and 3.
        assert_eq!(ae_mode_res_bitmap([1, 3]), 0x09);
        assert_eq!(ae_mode_res_bitmap([0, 1, 2, 3]), 0x0F);
        assert_eq!(ae_mode_res_bitmap([7]), 0);
    }

    #[test]
    fn info_from_flags() {
        assert_eq!(derive_info(&[0]), 0x03);
        assert_eq!(derive_info(&[V4L2_CTRL_FLAG_READ_ONLY]), 0x01);
        assert_eq!(derive_info(&[V4L2_CTRL_FLAG_WRITE_ONLY]), 0x02);
        assert_eq!(derive_info(&[V4L2_CTRL_FLAG_INACTIVE]), 0x07);
        assert_eq!(derive_info(&[0, V4L2_CTRL_FLAG_READ_ONLY]), 0x01);
    }

    #[test]
    fn unsigned_32_bit_values_reinterpret() {
        let exposure = ctl("exposure", 4, 1, false);
        assert_eq!(from_v4l2(&exposure, -1), 0xFFFF_FFFF);
        assert_eq!(from_v4l2(&exposure, 333), 333);
        let pantilt = ctl("pantilt", 8, 2, true);
        assert_eq!(from_v4l2(&pantilt, -36000), -36000);
        let hue = ctl("hue", 2, 1, true);
        assert_eq!(from_v4l2(&hue, -180), -180);
        assert_eq!(to_v4l2(0x8000_0000), None);
        assert_eq!(to_v4l2(-36000), Some(-36000));
    }
}
