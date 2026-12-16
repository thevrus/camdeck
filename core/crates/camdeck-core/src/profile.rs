//! Data-driven vendor profiles. A profile is a JSON file (see `docs/profile-schema.md`); the types here decode it
//! and turn display values into wire bytes and back. Port of `Sources/UVCKit/VendorProfile.swift`.
//!
//! The bundled profiles are the Swift app's own JSON files, embedded from `Sources/UVCKit/Resources/Profiles`
//! (single source of truth).

use crate::control;
use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

// MARK: HexInt

/// Integer that decodes from a JSON number or a "0x2E1A" style string (hex, with or without the prefix).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HexInt(pub i64);

impl<'de> Deserialize<'de> for HexInt {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = HexInt;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("an integer or a hex string like \"0x2E1A\"")
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<HexInt, E> {
                Ok(HexInt(v))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<HexInt, E> {
                i64::try_from(v).map(HexInt).map_err(|_| E::custom(format!("not an integer: {v}")))
            }
            fn visit_str<E: de::Error>(self, s: &str) -> Result<HexInt, E> {
                let t = if s.to_lowercase().starts_with("0x") { &s[2..] } else { s };
                i64::from_str_radix(t, 16).map(HexInt).map_err(|_| E::custom(format!("not an integer: {s}")))
            }
        }
        d.deserialize_any(V)
    }
}

impl Serialize for HexInt {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("0x{:04X}", self.0))
    }
}

// MARK: Encoding

/// How a profile control's value is laid out on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProfileEncoding {
    U8,
    U16le,
    I16le,
    /// One bit of a little-endian u16 feature mask. Writes need the current mask (rmw).
    BitInU16le { bit: u32 },
    /// One byte at `offset` inside a buffer whose length the device reports (GET_LEN). Writes need the current buffer (rmw).
    U8AtOffset { offset: usize },
    /// Little-endian u16 at `offset`, `offset + 1` inside a GET_LEN-sized buffer. Writes need the current buffer (rmw).
    U16leAtOffset { offset: usize },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawEncoding {
    Name(String),
    Object {
        #[serde(rename = "type")]
        kind: String,
        bit: Option<i64>,
        offset: Option<i64>,
    },
}

impl<'de> Deserialize<'de> for ProfileEncoding {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match RawEncoding::deserialize(d)? {
            RawEncoding::Name(s) => match s.as_str() {
                "u8" => Ok(Self::U8),
                "u16le" => Ok(Self::U16le),
                "i16le" => Ok(Self::I16le),
                _ => Err(de::Error::custom(format!("unknown encoding {s}"))),
            },
            RawEncoding::Object { kind, bit, offset } => match kind.as_str() {
                "bit-in-u16le" => {
                    let bit = bit.ok_or_else(|| de::Error::missing_field("bit"))?;
                    if !(0..16).contains(&bit) {
                        return Err(de::Error::custom("bit out of range"));
                    }
                    Ok(Self::BitInU16le { bit: bit as u32 })
                }
                "u8-at-offset" | "u16le-at-offset" => {
                    let offset = offset.ok_or_else(|| de::Error::missing_field("offset"))?;
                    // GET_LEN is a u16, so no buffer is longer than 65535 bytes.
                    if !(0..0xFFFF).contains(&offset) {
                        return Err(de::Error::custom("offset out of range"));
                    }
                    let offset = offset as usize;
                    Ok(if kind == "u8-at-offset" { Self::U8AtOffset { offset } } else { Self::U16leAtOffset { offset } })
                }
                _ => Err(de::Error::custom(format!("unknown encoding {kind}"))),
            },
        }
    }
}

impl Serialize for ProfileEncoding {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        match *self {
            Self::U8 => s.serialize_str("u8"),
            Self::U16le => s.serialize_str("u16le"),
            Self::I16le => s.serialize_str("i16le"),
            Self::BitInU16le { bit } => {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("type", "bit-in-u16le")?;
                m.serialize_entry("bit", &bit)?;
                m.end()
            }
            Self::U8AtOffset { offset } => {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("type", "u8-at-offset")?;
                m.serialize_entry("offset", &offset)?;
                m.end()
            }
            Self::U16leAtOffset { offset } => {
                let mut m = s.serialize_map(Some(2))?;
                m.serialize_entry("type", "u16le-at-offset")?;
                m.serialize_entry("offset", &offset)?;
                m.end()
            }
        }
    }
}

impl ProfileEncoding {
    /// Bytes on the wire, or `None` when the device decides (ask GET_LEN).
    pub fn size(&self) -> Option<usize> {
        match self {
            Self::U8 => Some(1),
            Self::U16le | Self::I16le | Self::BitInU16le { .. } => Some(2),
            Self::U8AtOffset { .. } | Self::U16leAtOffset { .. } => None,
        }
    }

    /// Whether `encode` needs the current device bytes (bit and offset encodings), so writes must be rmw.
    pub fn requires_current(&self) -> bool {
        !matches!(self, Self::U8 | Self::U16le | Self::I16le)
    }

    /// Bytes needed in the buffer for this encoding to decode or encode.
    pub fn minimum_count(&self) -> usize {
        match *self {
            Self::U8 => 1,
            Self::U16le | Self::I16le | Self::BitInU16le { .. } => 2,
            Self::U8AtOffset { offset } => offset + 1,
            Self::U16leAtOffset { offset } => offset + 2,
        }
    }

    pub fn decode(&self, b: &[u8]) -> Option<i64> {
        if b.len() < self.minimum_count() {
            return None;
        }
        let u16_at = |o: usize| i64::from(b[o]) | i64::from(b[o + 1]) << 8;
        Some(match *self {
            Self::U8 => i64::from(b[0]),
            Self::U16le => u16_at(0),
            Self::I16le => i64::from(u16_at(0) as u16 as i16),
            Self::BitInU16le { bit } => (u16_at(0) >> bit) & 1,
            Self::U8AtOffset { offset } => i64::from(b[offset]),
            Self::U16leAtOffset { offset } => u16_at(offset),
        })
    }

    /// `current` is the bytes just read from the device; required for bit and offset encodings, ignored otherwise.
    /// Offset encodings return the whole `current` buffer with only their byte(s) replaced.
    pub fn encode(&self, v: i64, current: Option<&[u8]>) -> Option<Vec<u8>> {
        let clamp_u8 = |v: i64| v.clamp(0, 0xFF) as u8;
        let clamp_u16 = |v: i64| v.clamp(0, 0xFFFF) as u16;
        match *self {
            Self::U8 => Some(vec![clamp_u8(v)]),
            Self::U16le => Some(clamp_u16(v).to_le_bytes().to_vec()),
            Self::I16le => Some((v.clamp(i16::MIN.into(), i16::MAX.into()) as i16 as u16).to_le_bytes().to_vec()),
            Self::BitInU16le { bit } => {
                let cur = current.filter(|c| c.len() >= 2)?;
                let mut mask = u16::from_le_bytes([cur[0], cur[1]]);
                if v != 0 {
                    mask |= 1 << bit;
                } else {
                    mask &= !(1 << bit);
                }
                Some(mask.to_le_bytes().to_vec())
            }
            Self::U8AtOffset { offset } => {
                let mut out = current.filter(|c| c.len() >= self.minimum_count())?.to_vec();
                out[offset] = clamp_u8(v);
                Some(out)
            }
            Self::U16leAtOffset { offset } => {
                let mut out = current.filter(|c| c.len() >= self.minimum_count())?.to_vec();
                let [lo, hi] = clamp_u16(v).to_le_bytes();
                out[offset] = lo;
                out[offset + 1] = hi;
                Some(out)
            }
        }
    }
}

// MARK: UI description

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileOption {
    pub label: String,
    pub value: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UiKind {
    Slider,
    Toggle,
    Picker,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileUI {
    pub kind: UiKind,
    // slider: min/max/step/default are in display units; wire = display * scale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f64>,
    /// printf-style, e.g. "%+.1f EV".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, rename = "default", skip_serializing_if = "Option::is_none")]
    pub default_value: Option<f64>,
    // picker
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ProfileOption>>,
    /// Read-back values (the device quantizes) are shown as the nearest option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_to_nearest: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileCondition {
    pub control: String,
    /// Wire value the referenced control must hold.
    pub equals: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileControl {
    pub id: String,
    pub title: String,
    pub symbol: String,
    pub section: String,
    /// Key into the profile's `units` table (or a raw GUID).
    pub unit: String,
    pub selector: i64,
    pub encoding: ProfileEncoding,
    pub ui: ProfileUI,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled_when: Option<ProfileCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rmw: Option<bool>,
}

impl ProfileControl {
    pub fn needs_read_modify_write(&self) -> bool {
        self.rmw.unwrap_or(false)
    }

    fn scale(&self) -> f64 {
        self.ui.scale.unwrap_or(1.0)
    }

    /// Slider range on the wire; `None` for other kinds or a slider without min/max.
    pub fn wire_range(&self) -> Option<std::ops::RangeInclusive<i64>> {
        if self.ui.kind != UiKind::Slider {
            return None;
        }
        let (lo, hi) = (self.ui.min?, self.ui.max?);
        let s = self.scale();
        Some(round_i64(lo * s)..=round_i64(hi * s))
    }

    /// Slider step on the wire (at least 1).
    pub fn wire_step(&self) -> i64 {
        round_i64(self.ui.step.unwrap_or(1.0) * self.scale()).max(1)
    }

    /// Clamps, snaps and quantizes a wire value to what this control can express.
    pub fn normalize(&self, wire: i64) -> i64 {
        match self.ui.kind {
            UiKind::Toggle => i64::from(wire != 0),
            UiKind::Slider => {
                let Some(r) = self.wire_range() else { return wire };
                let (lo, hi) = (*r.start(), *r.end());
                let s = self.wire_step();
                let snapped = lo + round_i64((wire - lo) as f64 / s as f64) * s;
                snapped.max(lo).min(hi)
            }
            UiKind::Picker => match (self.ui.snap_to_nearest, &self.ui.options) {
                // min_by_key keeps the first of equally near options, like Swift's min(by:).
                (Some(true), Some(opts)) if !opts.is_empty() => {
                    opts.iter().min_by_key(|o| (o.value - wire).abs()).map_or(wire, |o| o.value)
                }
                _ => wire,
            },
        }
    }

    pub fn display_text(&self, wire: i64) -> String {
        match self.ui.kind {
            UiKind::Toggle => (if wire != 0 { "on" } else { "off" }).to_string(),
            UiKind::Slider => format_c(self.ui.format.as_deref().unwrap_or("%g"), wire as f64 / self.scale()),
            UiKind::Picker => self
                .ui
                .options
                .as_ref()
                .and_then(|o| o.iter().find(|o| o.value == wire))
                .map_or_else(|| wire.to_string(), |o| o.label.clone()),
        }
    }

    /// Parses user text in display units ("-2.0", "250", "1/250", "auto", "on") to a wire value.
    pub fn wire_from_display(&self, s: &str) -> Option<i64> {
        let t = trim_whitespace(s).to_lowercase();
        match self.ui.kind {
            UiKind::Toggle => match t.as_str() {
                "on" | "1" | "true" | "yes" => Some(1),
                "off" | "0" | "false" | "no" => Some(0),
                _ => None,
            },
            UiKind::Slider => {
                let d: f64 = t.parse().ok()?;
                // Swift traps on nan/inf here; we reject instead.
                d.is_finite().then(|| round_i64(d * self.scale()))
            }
            UiKind::Picker => {
                let opts = self.ui.options.as_deref().unwrap_or(&[]);
                if let Some(o) = opts.iter().find(|o| o.label.to_lowercase() == t) {
                    return Some(o.value);
                }
                let n: i64 = t.parse().ok()?;
                opts.iter().find(|o| o.value == n).map(|o| o.value)
            }
        }
    }

    /// Wire value -> display units (slider: wire / scale; toggle: 0/1; picker: the option's value).
    pub fn display_value(&self, wire: i64) -> f64 {
        if self.ui.kind == UiKind::Slider { wire as f64 / self.scale() } else { wire as f64 }
    }

    /// Display units -> normalized wire value.
    pub fn wire_from_display_value(&self, d: f64) -> i64 {
        self.normalize(if self.ui.kind == UiKind::Slider { round_i64(d * self.scale()) } else { round_i64(d) })
    }

    /// Display units -> text, e.g. 0.6 -> "+0.6 EV", 250 -> "1/250".
    pub fn format_display(&self, d: f64) -> String {
        self.display_text(self.wire_from_display_value(d))
    }

    pub fn is_enabled(&self, values: &HashMap<String, i64>) -> bool {
        match &self.enabled_when {
            None => true,
            Some(w) => values.get(&w.control) == Some(&w.equals),
        }
    }
}

/// Swift `Int(x.rounded())`: round half away from zero (Rust saturates where Swift would trap).
fn round_i64(x: f64) -> i64 {
    x.round() as i64
}

/// Swift `CharacterSet.whitespaces`: spaces and tabs, but not line breaks.
fn trim_whitespace(s: &str) -> &str {
    s.trim_matches(|c: char| c == '\t' || (c.is_whitespace() && !matches!(c, '\n' | '\r' | '\u{0B}' | '\u{0C}' | '\u{85}' | '\u{2028}' | '\u{2029}')))
}

// MARK: printf-style formatting

/// The subset of C `printf` that profile `format` strings use: one numeric conversion
/// (`f F e E g G d i`) with flags `-+ 0#`, width and precision, plus `%%`. Other conversions are left as text.
pub fn format_c(fmt: &str, v: f64) -> String {
    let chars: Vec<char> = fmt.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let start = i;
        i += 1;
        if chars.get(i) == Some(&'%') {
            out.push('%');
            i += 1;
            continue;
        }
        let (mut left, mut plus, mut space, mut zero, mut alt) = (false, false, false, false, false);
        while let Some(&c) = chars.get(i) {
            match c {
                '-' => left = true,
                '+' => plus = true,
                ' ' => space = true,
                '0' => zero = true,
                '#' => alt = true,
                _ => break,
            }
            i += 1;
        }
        let mut width = 0usize;
        while let Some(d) = chars.get(i).and_then(|c| c.to_digit(10)) {
            width = width * 10 + d as usize;
            i += 1;
        }
        let mut prec: Option<usize> = None;
        if chars.get(i) == Some(&'.') {
            i += 1;
            let mut p = 0usize;
            while let Some(d) = chars.get(i).and_then(|c| c.to_digit(10)) {
                p = p * 10 + d as usize;
                i += 1;
            }
            prec = Some(p);
        }
        while matches!(chars.get(i), Some('l' | 'h' | 'L')) {
            i += 1;
        }
        let Some(&conv) = chars.get(i) else {
            out.extend(&chars[start..]);
            break;
        };
        i += 1;
        let neg = v.is_sign_negative() && !v.is_nan();
        let a = v.abs();
        let mut finite = true;
        let body = if !a.is_finite() {
            finite = false;
            let s = if a.is_nan() { "nan" } else { "inf" };
            if conv.is_ascii_uppercase() { s.to_uppercase() } else { s.to_string() }
        } else {
            match conv {
                'f' | 'F' => format!("{:.*}", prec.unwrap_or(6), a),
                'e' | 'E' => fmt_e(a, prec.unwrap_or(6), conv == 'E'),
                'g' | 'G' => fmt_g(a, prec.unwrap_or(6), alt, conv == 'G'),
                'd' | 'i' => format!("{}", a.trunc() as i64),
                _ => {
                    out.extend(&chars[start..i]);
                    continue;
                }
            }
        };
        let sign = if neg {
            "-"
        } else if plus {
            "+"
        } else if space {
            " "
        } else {
            ""
        };
        let len = sign.len() + body.chars().count();
        let pad = width.saturating_sub(len);
        if left {
            out.push_str(sign);
            out.push_str(&body);
            out.extend(std::iter::repeat_n(' ', pad));
        } else if zero && finite {
            out.push_str(sign);
            out.extend(std::iter::repeat_n('0', pad));
            out.push_str(&body);
        } else {
            out.extend(std::iter::repeat_n(' ', pad));
            out.push_str(sign);
            out.push_str(&body);
        }
    }
    out
}

/// C-style `%e` body of a non-negative finite value: `d.ddde+XX`.
fn fmt_e(a: f64, prec: usize, upper: bool) -> String {
    let s = format!("{a:.prec$e}");
    let (mant, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let e = if upper { 'E' } else { 'e' };
    format!("{mant}{e}{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// C-style `%g` body of a non-negative finite value.
fn fmt_g(a: f64, prec: usize, alt: bool, upper: bool) -> String {
    let p = if prec == 0 { 1 } else { prec };
    let x: i32 = if a == 0.0 {
        0
    } else {
        let s = format!("{a:.prec$e}", prec = p - 1);
        s.split_once('e').and_then(|(_, e)| e.parse().ok()).unwrap_or(0)
    };
    let strip = |s: String| -> String {
        if alt || !s.contains('.') { s } else { s.trim_end_matches('0').trim_end_matches('.').to_string() }
    };
    if x < -4 || x >= p as i32 {
        let s = fmt_e(a, p - 1, upper);
        let (mant, rest) = s.split_at(s.find(['e', 'E']).unwrap_or(s.len()));
        format!("{}{rest}", strip(mant.to_string()))
    } else {
        strip(format!("{:.*}", (p as i32 - 1 - x) as usize, a))
    }
}

// MARK: Profile

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForbiddenSelector {
    /// Key into the profile's `units` table (or a raw GUID).
    pub unit: String,
    pub selector: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMatch {
    #[serde(rename = "vendorID")]
    pub vendor_id: HexInt,
    #[serde(default, rename = "productIDs", skip_serializing_if = "Option::is_none")]
    pub product_ids: Option<Vec<HexInt>>,
}

/// Vendor-tuned "natural" defaults, preferred over GET_DEF by Restore Defaults.
/// `standard`: standard control id -> wire value. `profile`: profile control id -> display value.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NaturalDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standard: Option<HashMap<String, i64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<HashMap<String, f64>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceProfile {
    pub name: String,
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub matcher: Option<ProfileMatch>,
    /// Alias -> extension unit GUID. Unit IDs are always resolved from the parsed descriptor.
    pub units: HashMap<String, String>,
    pub controls: Vec<ProfileControl>,
    pub forbidden_selectors: Vec<ForbiddenSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub natural_defaults: Option<NaturalDefaults>,
}

/// Why a profile was rejected.
#[derive(Debug)]
pub enum ProfileError {
    Json(serde_json::Error),
    Io(std::io::Error),
    /// A structural check in [`DeviceProfile::validate`] failed.
    Invalid(String),
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "{e}"),
            Self::Invalid(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for ProfileError {}

/// Whether `s` is a canonical 8-4-4-4-12 UUID string (Foundation's `UUID(uuidString:)`).
fn is_uuid(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

impl DeviceProfile {
    /// Unknown cameras: no vendor controls, nothing forbidden.
    pub fn generic() -> Self {
        Self {
            name: "Generic UVC".into(),
            matcher: None,
            units: HashMap::new(),
            controls: Vec::new(),
            forbidden_selectors: Vec::new(),
            natural_defaults: None,
        }
    }

    pub fn matches(&self, vendor_id: u16, product_id: u16) -> bool {
        let Some(m) = &self.matcher else { return false };
        if m.vendor_id.0 != i64::from(vendor_id) {
            return false;
        }
        m.product_ids.as_ref().is_none_or(|ids| ids.iter().any(|p| p.0 == i64::from(product_id)))
    }

    /// Resolves a unit alias (or raw GUID) to a lowercase GUID.
    pub fn guid_for(&self, unit_ref: &str) -> String {
        self.units.get(unit_ref).map_or(unit_ref, String::as_str).to_lowercase()
    }

    pub fn control(&self, id: &str) -> Option<&ProfileControl> {
        self.controls.iter().find(|c| c.id == id)
    }

    pub fn is_forbidden(&self, unit_guid: &str, selector: i64) -> bool {
        let g = unit_guid.to_lowercase();
        self.forbidden_selectors.iter().any(|f| self.guid_for(&f.unit) == g && f.selector == selector)
    }

    fn knows_unit(&self, unit: &str) -> bool {
        self.units.contains_key(unit) || is_uuid(unit)
    }

    /// Structural checks beyond what deserialization enforces.
    pub fn validate(&self) -> Result<(), ProfileError> {
        let bad = |m: String| Err(ProfileError::Invalid(m));
        let mut seen = HashSet::new();
        for c in &self.controls {
            let fail = |m: &str| ProfileError::Invalid(format!("{}/{}: {m}", self.name, c.id));
            if !seen.insert(c.id.as_str()) {
                return Err(fail("duplicate id"));
            }
            if !self.knows_unit(&c.unit) {
                return Err(fail(&format!("unknown unit {}", c.unit)));
            }
            if !(0..=255).contains(&c.selector) {
                return Err(fail("selector out of range"));
            }
            if c.encoding.requires_current() && !c.needs_read_modify_write() {
                return Err(fail(&format!("{:?} requires rmw", c.encoding)));
            }
            match c.ui.kind {
                UiKind::Slider => match (c.ui.min, c.ui.max) {
                    (Some(lo), Some(hi)) if hi > lo => {}
                    _ => return Err(fail("slider needs min < max")),
                },
                UiKind::Picker => {
                    if c.ui.options.as_ref().is_none_or(Vec::is_empty) {
                        return Err(fail("picker needs options"));
                    }
                }
                UiKind::Toggle => {}
            }
        }
        for c in &self.controls {
            if let Some(w) = &c.enabled_when
                && self.control(&w.control).is_none()
            {
                return bad(format!("{}/{}: enabledWhen references unknown control {}", self.name, c.id, w.control));
            }
        }
        if let Some(nd) = &self.natural_defaults {
            for k in nd.standard.iter().flat_map(HashMap::keys) {
                if control::StandardControl::by_id(k).is_none() {
                    return bad(format!("{}: naturalDefaults.standard has unknown control {k}", self.name));
                }
            }
            for k in nd.profile.iter().flat_map(HashMap::keys) {
                if self.control(k).is_none() {
                    return bad(format!("{}: naturalDefaults.profile has unknown control {k}", self.name));
                }
            }
        }
        for f in &self.forbidden_selectors {
            if !self.knows_unit(&f.unit) {
                return bad(format!("{}: forbidden selector references unknown unit {}", self.name, f.unit));
            }
        }
        Ok(())
    }

    /// Parses and validates one profile document.
    pub fn from_json(data: &[u8]) -> Result<Self, ProfileError> {
        let p: Self = serde_json::from_slice(data).map_err(ProfileError::Json)?;
        p.validate()?;
        Ok(p)
    }
}

// MARK: Loading

/// The profiles shipped with the app, embedded from the Swift resource directory, in file-name order.
const BUNDLED_JSON: [(&str, &str); 3] = [
    (
        "anker-powerconf-c200.json",
        include_str!("../../../../Sources/UVCKit/Resources/Profiles/anker-powerconf-c200.json"),
    ),
    ("ankerwork-c310.json", include_str!("../../../../Sources/UVCKit/Resources/Profiles/ankerwork-c310.json")),
    ("insta360-link.json", include_str!("../../../../Sources/UVCKit/Resources/Profiles/insta360-link.json")),
];

/// A bundled profile that fails to parse or validate is a build defect (the JSON is compiled in), and dropping
/// it silently would also drop its forbidden selectors from the guard, so it panics instead.
static BUNDLED: LazyLock<Vec<DeviceProfile>> = LazyLock::new(|| {
    BUNDLED_JSON
        .iter()
        .map(|(file, json)| {
            DeviceProfile::from_json(json.as_bytes())
                .unwrap_or_else(|e| panic!("bundled profile {file} is invalid: {e}"))
        })
        .collect()
});

/// Profiles shipped inside the app only (a user's own profiles cannot change results).
pub fn bundled() -> &'static [DeviceProfile] {
    &BUNDLED
}

/// Every `.json` file in `dir`, sorted by file name. A missing directory yields nothing; files that fail to
/// decode or validate are returned in the second list instead of being loaded.
pub fn load_dir_report(dir: &Path) -> (Vec<DeviceProfile>, Vec<(PathBuf, ProfileError)>) {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("json")))
                .collect()
        })
        .unwrap_or_default();
    paths.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
    let (mut ok, mut rejected) = (Vec::new(), Vec::new());
    for p in paths {
        let parsed = std::fs::read(&p).map_err(ProfileError::Io).and_then(|d| DeviceProfile::from_json(&d));
        match parsed {
            Ok(profile) => ok.push(profile),
            Err(e) => rejected.push((p, e)),
        }
    }
    (ok, rejected)
}

/// [`load_dir_report`] without the rejects.
pub fn load_dir(dir: &Path) -> Vec<DeviceProfile> {
    load_dir_report(dir).0
}

/// First profile matching the camera.
pub fn find(profiles: &[DeviceProfile], vendor_id: u16, product_id: u16) -> Option<&DeviceProfile> {
    profiles.iter().find(|p| p.matches(vendor_id, product_id))
}

/// The bundled profile for the camera, or the generic one.
pub fn profile(vendor_id: u16, product_id: u16) -> DeviceProfile {
    find(bundled(), vendor_id, product_id).cloned().unwrap_or_else(DeviceProfile::generic)
}
