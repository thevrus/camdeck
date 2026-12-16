//! Standard UVC controls (camera terminal and processing unit).
//! Port of `Sources/UVCKit/UVCControl.swift`.

use crate::topology::Topology;
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UnitKind {
    CameraTerminal,
    ProcessingUnit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    View,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Widget {
    Slider,
    Toggle,
    Picker(Vec<(i64, &'static str)>),
    PanTilt,
}

/// One standard control. `id` is the stable key shared with the Swift app and presets ("zoom", "pantilt", …);
/// backends map on `id`, not on `selector`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StandardControl {
    pub id: &'static str,
    pub name: &'static str,
    pub unit: UnitKind,
    pub selector: u8,
    /// Payload size in bytes.
    pub size: usize,
    /// Number of packed values (2 for pan/tilt).
    pub value_count: usize,
    pub signed: bool,
    /// Bit position in the unit's bmControls.
    pub bit: u32,
    pub widget: Widget,
    pub group: Group,
}

impl StandardControl {
    /// Little-endian decode of the packed values (one per `value_count`), sign-extended when `signed`.
    /// `None` when `bytes` is shorter than `size`.
    pub fn decode(&self, bytes: &[u8]) -> Option<Vec<i64>> {
        let w = self.size / self.value_count;
        if bytes.len() < self.size {
            return None;
        }
        Some(
            (0..self.value_count)
                .map(|n| {
                    let mut u: u64 = 0;
                    for k in 0..w {
                        u |= u64::from(bytes[n * w + k]) << (8 * k);
                    }
                    if self.signed {
                        let shift = 64 - 8 * w as u32;
                        ((u << shift) as i64) >> shift
                    } else {
                        u as i64
                    }
                })
                .collect(),
        )
    }

    /// Little-endian encode; missing values are zero, extra values are ignored.
    pub fn encode(&self, values: &[i64]) -> Vec<u8> {
        let w = self.size / self.value_count;
        let mut out = vec![0u8; self.size];
        for n in 0..self.value_count.min(values.len()) {
            let u = values[n] as u64;
            for k in 0..w {
                out[n * w + k] = ((u >> (8 * k)) & 0xFF) as u8;
            }
        }
        out
    }

    /// The standard control with this stable id.
    pub fn by_id(id: &str) -> Option<&'static StandardControl> {
        ALL.iter().find(|c| c.id == id)
    }
}

/// CT ae-mode bitmap: auto (2) or aperture priority (8) means the camera drives exposure time.
pub fn is_auto_exposure(mode: i64) -> bool {
    mode & 0x0A != 0
}

#[allow(clippy::too_many_arguments)]
fn ctl(
    id: &'static str,
    name: &'static str,
    unit: UnitKind,
    selector: u8,
    size: usize,
    value_count: usize,
    signed: bool,
    bit: u32,
    widget: Widget,
    group: Group,
) -> StandardControl {
    StandardControl { id, name, unit, selector, size, value_count, signed, bit, widget, group }
}

/// Every standard control, in the Swift `UVCControl.all` order.
pub static ALL: LazyLock<Vec<StandardControl>> = LazyLock::new(|| {
    use Group::{Image, View};
    use UnitKind::{CameraTerminal as CT, ProcessingUnit as PU};
    use Widget::{PanTilt, Slider, Toggle};
    vec![
        // Camera terminal
        ctl("ae-mode", "Auto Exposure", CT, 0x02, 1, 1, false, 1, Toggle, Image),
        ctl("exposure", "Exposure", CT, 0x04, 4, 1, false, 3, Slider, Image),
        ctl("focus-auto", "Autofocus", CT, 0x08, 1, 1, false, 17, Toggle, View),
        ctl("focus", "Focus", CT, 0x06, 2, 1, false, 5, Slider, View),
        ctl("zoom", "Zoom", CT, 0x0B, 2, 1, false, 9, Slider, View),
        ctl("pantilt", "Pan / Tilt", CT, 0x0D, 8, 2, true, 11, PanTilt, View),
        ctl("roll", "Roll", CT, 0x0F, 2, 1, true, 13, Slider, View),
        // Processing unit
        ctl("brightness", "Brightness", PU, 0x02, 2, 1, true, 0, Slider, Image),
        ctl("contrast", "Contrast", PU, 0x03, 2, 1, false, 1, Slider, Image),
        ctl("hue", "Hue", PU, 0x06, 2, 1, true, 2, Slider, Image),
        ctl("saturation", "Saturation", PU, 0x07, 2, 1, false, 3, Slider, Image),
        ctl("sharpness", "Sharpness", PU, 0x08, 2, 1, false, 4, Slider, Image),
        ctl("gamma", "Gamma", PU, 0x09, 2, 1, false, 5, Slider, Image),
        ctl("wb-auto", "Auto White Balance", PU, 0x0B, 1, 1, false, 12, Toggle, Image),
        ctl("wb-temp", "White Balance", PU, 0x0A, 2, 1, false, 6, Slider, Image),
        ctl("backlight", "Backlight Comp.", PU, 0x01, 2, 1, false, 8, Slider, Image),
        ctl("gain", "Gain", PU, 0x04, 2, 1, false, 9, Slider, Image),
        ctl(
            "powerline",
            "Power Line",
            PU,
            0x05,
            1,
            1,
            false,
            10,
            Widget::Picker(vec![(0, "Off"), (1, "50 Hz"), (2, "60 Hz"), (3, "Auto")]),
            Image,
        ),
    ]
});

/// Controls whose bmControls bit is set in the given descriptor topology.
pub fn available_controls(topology: &Topology) -> Vec<StandardControl> {
    ALL.iter()
        .filter(|c| {
            let unit = match c.unit {
                UnitKind::CameraTerminal => topology.camera_terminal,
                UnitKind::ProcessingUnit => topology.processing_unit,
            };
            unit.is_some_and(|u| u.supports(c.bit))
        })
        .cloned()
        .collect()
}

/// A control plus everything read from the device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlState {
    pub control: StandardControl,
    pub min: Option<Vec<i64>>,
    pub max: Option<Vec<i64>>,
    pub res: Option<Vec<i64>>,
    pub def: Option<Vec<i64>>,
    pub cur: Option<Vec<i64>>,
    /// GET_INFO capability byte (bit0 GET, bit1 SET, bit2 disabled by automatic mode).
    pub info: Option<u8>,
}

impl ControlState {
    pub fn id(&self) -> &'static str {
        self.control.id
    }

    /// SET is allowed unless GET_INFO says otherwise; an unreadable info byte counts as settable (0x03).
    pub fn can_set(&self) -> bool {
        self.info.unwrap_or(0x03) & 0x02 != 0
    }
}
