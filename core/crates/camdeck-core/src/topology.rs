//! What the configuration descriptor says about the VideoControl interface.
//! Port of `Sources/UVCKit/UVCDescriptors.swift`.

/// A unit (camera terminal / processing unit) with its bmControls bitmap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitInfo {
    pub id: u8,
    pub bm_controls: u32,
}

impl UnitInfo {
    pub fn supports(&self, bit: u32) -> bool {
        bit < 32 && self.bm_controls & (1 << bit) != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionUnit {
    pub id: u8,
    /// Canonical lowercase UUID string (first three GUID fields are little-endian on the wire).
    pub guid: String,
    pub num_controls: u8,
    pub bm_controls: Vec<u8>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topology {
    pub has_video_control: bool,
    pub control_interface: u8,
    pub camera_terminal: Option<UnitInfo>,
    pub processing_unit: Option<UnitInfo>,
    pub extension_units: Vec<ExtensionUnit>,
}

impl Topology {
    pub fn extension_unit(&self, id: u8) -> Option<&ExtensionUnit> {
        self.extension_units.iter().find(|u| u.id == id)
    }

    pub fn extension_unit_by_guid(&self, guid: &str) -> Option<&ExtensionUnit> {
        let g = guid.to_ascii_lowercase();
        self.extension_units.iter().find(|u| u.guid == g)
    }
}

/// Parses a full configuration descriptor blob (as the OS reports it for the device).
///
/// Same semantics as Swift `UVCDescriptors.parse`: the camera terminal, processing unit and
/// `control_interface` come from the first VideoControl interface, extension units from every one. For a
/// multi-function device (two cameras in one USB device) use [`parse_interface`].
pub fn parse(bytes: &[u8]) -> Topology {
    parse_filtered(bytes, None)
}

/// Like [`parse`], but only units of the VideoControl interface whose `bInterfaceNumber` is `interface`,
/// so each function of a multi-function camera gets its own topology. `None` is exactly [`parse`].
/// If no VideoControl interface has that number, `has_video_control` is false.
pub fn parse_interface(bytes: &[u8], interface: Option<u8>) -> Topology {
    parse_filtered(bytes, interface)
}

fn parse_filtered(bytes: &[u8], only: Option<u8>) -> Topology {
    let mut topo = Topology::default();
    let mut in_vc = false;
    let mut i = 0usize;
    while i + 2 <= bytes.len() {
        let len = bytes[i] as usize;
        if len < 2 || i + len > bytes.len() {
            break;
        }
        let d = &bytes[i..i + len];
        let ty = d[1];
        if ty == 0x04 && len >= 9 {
            // interface
            let (cls, sub) = (d[5], d[6]);
            in_vc = cls == 0x0E && sub == 0x01 && only.is_none_or(|n| n == d[2]);
            if in_vc && !topo.has_video_control {
                topo.has_video_control = true;
                topo.control_interface = d[2];
            }
        } else if ty == 0x24 && in_vc && len >= 4 {
            // CS_INTERFACE within VC
            match d[2] {
                // INPUT_TERMINAL; only the camera terminal (wTerminalType 0x0201) carries the controls we want.
                0x02 if len >= 15 && u16::from(d[4]) | u16::from(d[5]) << 8 == 0x0201 && topo.camera_terminal.is_none() => {
                    if let Some(m) = mask(d, 15, d[14] as usize) {
                        topo.camera_terminal = Some(UnitInfo { id: d[3], bm_controls: m });
                    }
                }
                // PROCESSING_UNIT
                0x05 if len >= 8 && topo.processing_unit.is_none() => {
                    if let Some(m) = mask(d, 8, d[7] as usize) {
                        topo.processing_unit = Some(UnitInfo { id: d[3], bm_controls: m });
                    }
                }
                // EXTENSION_UNIT
                0x06 if len >= 22 => {
                    let size_idx = 22 + d[21] as usize;
                    if size_idx < len {
                        let start = size_idx + 1;
                        let end = (start + d[size_idx] as usize).min(len);
                        topo.extension_units.push(ExtensionUnit {
                            id: d[3],
                            guid: guid_string(&d[4..20]),
                            num_controls: d[20],
                            bm_controls: if start <= end { d[start..end].to_vec() } else { Vec::new() },
                        });
                    }
                }
                _ => {}
            }
        }
        i += len;
    }
    topo
}

/// Little-endian bmControls bitmap of up to 4 bytes (longer bitmaps keep their low 32 bits).
/// `None` when the declared size runs past the descriptor.
fn mask(d: &[u8], from: usize, size: usize) -> Option<u32> {
    if from + size > d.len() {
        return None;
    }
    let mut m = 0u32;
    for k in 0..size.min(4) {
        m |= u32::from(d[from + k]) << (8 * k);
    }
    Some(m)
}

/// Canonical lowercase UUID; the first three fields are little-endian on the wire.
fn guid_string(g: &[u8]) -> String {
    fn h<'a>(s: impl Iterator<Item = &'a u8>) -> String {
        s.map(|b| format!("{b:02x}")).collect()
    }
    format!(
        "{}-{}-{}-{}-{}",
        h(g[0..4].iter().rev()),
        h(g[4..6].iter().rev()),
        h(g[6..8].iter().rev()),
        h(g[8..10].iter()),
        h(g[10..16].iter())
    )
}
