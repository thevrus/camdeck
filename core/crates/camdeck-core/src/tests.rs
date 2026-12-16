//! Ports of `Tests/UVCKitTests/{Descriptor,Profile,AnkerProfile,UserProfile}Tests.swift` and the
//! rate-limiter / transport / guard parts of `DriverTests.swift`. Fixtures are the Swift ones.

use crate::backend::{BackendError, ControlBackend, DeviceInfo, Query};
use crate::control::{self, ControlState, StandardControl};
use crate::device::Device;
use crate::fake::{Call, FakeBackend};
use crate::profile::{self, DeviceProfile, HexInt, ProfileControl, ProfileEncoding, format_c};
use crate::topology::{self, ExtensionUnit, Topology};
use crate::transport::{
    self, ForbiddenSelectorKey, RateLimiter, Scheduler, Transport, all_forbidden_selectors, guard_write,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

// MARK: Helpers

fn fixture_hex(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../Tests/UVCKitTests/Fixtures");
    let text = std::fs::read_to_string(format!("{path}/{name}.txt")).expect("fixture");
    text.split_whitespace().filter_map(|t| u8::from_str_radix(t, 16).ok()).collect()
}

fn link2c_topology() -> Topology {
    topology::parse(&fixture_hex("link2c_config"))
}

fn instant() -> Arc<Scheduler> {
    Arc::new(Scheduler::instant())
}

fn info(vid: u16, pid: u16, name: &str, topology: Topology) -> DeviceInfo {
    DeviceInfo { vendor_id: vid, product_id: pid, name: name.into(), serial_number: None, path: "fake".into(), topology }
}

fn link_profile() -> DeviceProfile {
    profile::find(profile::bundled(), 0x2E1A, 0x4C03).expect("link profile").clone()
}

fn link_control(id: &str) -> ProfileControl {
    link_profile().control(id).expect("control").clone()
}

const XU9: &str = "faf1672d-b71b-4793-8c91-7b1c9b7f95f8";

// GUIDs as raw descriptor bytes (first three fields little-endian on the wire).
// C310: cameractrls.py ANKERWORK_GUID, verbatim. C200: lsusb {6CB3ABAC-B431-5316-C4AC-D27A1F11A12E}, unit 6.
const C310_GUID_BYTES: [u8; 16] = [0xa2, 0x9e, 0x76, 0x41, 0xde, 0x04, 0x47, 0xe3, 0x8b, 0x2b, 0xf4, 0x34, 0x1a, 0xff, 0x00, 0x3b];
const C200_GUID_BYTES: [u8; 16] = [0xac, 0xab, 0xb3, 0x6c, 0x31, 0xb4, 0x16, 0x53, 0xc4, 0xac, 0xd2, 0x7a, 0x1f, 0x11, 0xa1, 0x2e];

/// Minimal config descriptor: a VideoControl interface with one extension unit.
fn one_xu_topology(unit: u8, guid: &[u8; 16]) -> Topology {
    let mut d = vec![0x09, 0x04, 0x00, 0x00, 0x00, 0x0E, 0x01, 0x00, 0x00];
    d.extend([28, 0x24, 0x06, unit]);
    d.extend(guid);
    d.extend([15, 1, 4, 3, 0x00, 0xf8, 0x27, 0]);
    topology::parse(&d)
}

fn anker(pid: u16) -> DeviceProfile {
    profile::find(profile::bundled(), 0x291A, pid).expect("anker profile").clone()
}

fn ids(p: &DeviceProfile) -> Vec<&str> {
    p.controls.iter().map(|c| c.id.as_str()).collect()
}

/// The 61-byte sel 2 record captured from the Link 2C (zoom 100, X = Y = 0x7FFF).
fn sel2() -> Vec<u8> {
    let mut v = vec![0x00, 0x10];
    v.extend([0u8; 36]);
    v.extend([0xff, 0x7f, 0xff, 0x7f]);
    v.extend([0u8; 8]);
    v.extend([0x64, 0x00, 0x3e, 0xfe, 0x22, 0x08, 0x00, 0x00, 0x00, 0x00, 0x01]);
    v
}

fn link2c_device(fake: &FakeBackend) -> Device<FakeBackend> {
    fake.set_cur(9, 2, &sel2());
    Device::with_scheduler(info(0x2E1A, 0x4C03, "Insta360 Link 2C", link2c_topology()), fake.clone(), instant())
}

// MARK: Descriptors

#[test]
fn camera_terminal() {
    let t = link2c_topology();
    assert!(t.has_video_control);
    assert_eq!(t.control_interface, 0);
    let ct = t.camera_terminal.unwrap();
    assert_eq!(ct.id, 1);
    assert_eq!(ct.bm_controls, 0x027A20);
}

#[test]
fn processing_unit() {
    let pu = link2c_topology().processing_unit.unwrap();
    assert_eq!(pu.id, 5);
    assert_eq!(pu.bm_controls, 0x145F);
}

#[test]
fn extension_units() {
    let t = link2c_topology();
    assert_eq!(t.extension_units.iter().map(|u| u.id).collect::<Vec<_>>(), [9, 10, 11]);
    assert_eq!(
        t.extension_units.iter().map(|u| u.guid.as_str()).collect::<Vec<_>>(),
        [
            "faf1672d-b71b-4793-8c91-7b1c9b7f95f8",
            "e307e649-4618-a3ff-82fc-2d8b5f216773",
            "a8bd5df2-1a98-474e-8dd0-d92672d194fa",
        ]
    );
    assert_eq!(t.extension_units[0].num_controls, 11);
    assert_eq!(t.extension_units[0].bm_controls, [0xff, 0xff, 0xff, 0xff]);
}

#[test]
fn available_controls() {
    let ids: Vec<&str> = {
        let t = link2c_topology();
        control::available_controls(&t).iter().map(|c| c.id).collect()
    };
    for want in ["zoom", "focus", "focus-auto", "pantilt", "roll", "brightness", "wb-temp"] {
        assert!(ids.contains(&want), "missing {want}");
    }
    assert!(!ids.contains(&"exposure"));
    assert!(!ids.contains(&"gain"));
}

#[test]
fn truncated_descriptors_do_not_panic() {
    let full = fixture_hex("link2c_config");
    for n in 0..full.len() {
        let _ = topology::parse(&full[..n]);
    }
    assert_eq!(topology::parse(&[]), Topology::default());
    // A zero-length descriptor stops the walk.
    assert_eq!(topology::parse(&[0, 0, 0, 0]), Topology::default());
}

fn std_control(id: &str) -> StandardControl {
    StandardControl::by_id(id).unwrap().clone()
}

#[test]
fn pan_tilt_codec() {
    let c = std_control("pantilt");
    let bytes = c.encode(&[-36000, 72000]);
    assert_eq!(bytes.len(), 8);
    assert_eq!(c.decode(&bytes), Some(vec![-36000, 72000]));
    assert_eq!(c.decode(&bytes[..7]), None);
}

#[test]
fn signed_standard_control_round_trip() {
    let hue = std_control("hue");
    assert_eq!(hue.encode(&[-15]), [0xF1, 0xFF]);
    assert_eq!(hue.decode(&[0xF1, 0xFF]), Some(vec![-15]));
    assert_eq!(hue.decode(&hue.encode(&[15])), Some(vec![15]));
    assert_eq!(hue.decode(&hue.encode(&[0])), Some(vec![0]));
    let pt = std_control("pantilt");
    assert_eq!(pt.decode(&pt.encode(&[-522_000, 360_000])), Some(vec![-522_000, 360_000]));
    let contrast = std_control("contrast");
    assert_eq!(contrast.decode(&[0xFF, 0xFF]), Some(vec![65535]), "unsigned controls do not sign-extend");
}

#[test]
fn standard_table_matches_swift() {
    assert_eq!(control::ALL.len(), 18);
    let z = std_control("zoom");
    assert_eq!((z.selector, z.size, z.bit, z.signed), (0x0B, 2, 9, false));
    let pl = std_control("powerline");
    assert_eq!(pl.widget, control::Widget::Picker(vec![(0, "Off"), (1, "50 Hz"), (2, "60 Hz"), (3, "Auto")]));
    assert!(control::is_auto_exposure(2) && control::is_auto_exposure(8) && !control::is_auto_exposure(1));
}

#[test]
fn control_state_can_set() {
    let mk = |info| ControlState { control: std_control("zoom"), min: None, max: None, res: None, def: None, cur: None, info };
    assert!(mk(None).can_set());
    assert!(mk(Some(0x03)).can_set());
    assert!(!mk(Some(0x01)).can_set());
}

// MARK: Profiles

#[test]
fn bundled_profile_decodes() {
    assert_eq!(profile::bundled().len(), 3);
    let p = link_profile();
    assert_eq!(p.name, "Insta360 Link");
    assert_eq!(ids(&p), ["aeMode", "ev", "iso", "shutter", "hdr"]);
    assert_eq!(profile::profile(1, 1), DeviceProfile::generic());
    assert!(DeviceProfile::generic().controls.is_empty());
}

#[test]
fn every_control_unit_is_in_fixture() {
    let t = link2c_topology();
    let p = link_profile();
    for c in &p.controls {
        assert!(t.extension_unit_by_guid(&p.guid_for(&c.unit)).is_some(), "{} unit missing from descriptor", c.id);
    }
    for f in &p.forbidden_selectors {
        assert!(t.extension_unit_by_guid(&p.guid_for(&f.unit)).is_some());
    }
}

#[test]
fn i16le_ev() {
    let ev = link_control("ev");
    assert_eq!(ev.encoding.encode(-200, None), Some(vec![0x38, 0xFF]));
    assert_eq!(ev.encoding.decode(&[0x38, 0xFF]), Some(-200));
    assert_eq!(ev.encoding.encode(60, None), Some(vec![60, 0]));
    assert_eq!(ev.wire_from_display("-2.0"), Some(-200));
    assert_eq!(ev.display_text(60), "+0.6 EV");
    assert_eq!(ev.normalize(999), 300);
    assert_eq!(ev.normalize(-97), -100);
}

#[test]
fn u16le() {
    let iso = link_control("iso");
    assert_eq!(iso.encoding.encode(800, None), Some(vec![0x20, 0x03]));
    assert_eq!(iso.encoding.decode(&[0x20, 0x03]), Some(800));
}

#[test]
fn shutter_readback_snaps_to_nearest_option() {
    let s = link_control("shutter");
    assert_eq!(s.normalize(29), 30);
    assert_eq!(s.display_text(250), "1/250");
    assert_eq!(s.wire_from_display("250"), Some(250));
    assert_eq!(s.wire_from_display("1/250"), Some(250));
}

#[test]
fn bit_rmw() {
    let hdr = link_control("hdr");
    assert!(hdr.needs_read_modify_write());
    assert_eq!(hdr.encoding.encode(1, None), None, "bit writes need the current mask");
    assert_eq!(hdr.encoding.encode(1, Some(&[0xC0, 0x01])), Some(vec![0xC4, 0x01]));
    assert_eq!(hdr.encoding.encode(0, Some(&[0xC4, 0x01])), Some(vec![0xC0, 0x01]));
    // Other bits survive in both directions.
    assert_eq!(hdr.encoding.encode(1, Some(&[0xFB, 0xFF])), Some(vec![0xFF, 0xFF]));
    assert_eq!(hdr.encoding.encode(0, Some(&[0xFF, 0xFF])), Some(vec![0xFB, 0xFF]));
    assert_eq!(hdr.encoding.decode(&[0xC4, 0x01]), Some(1));
    assert_eq!(hdr.encoding.decode(&[0xC0, 0x01]), Some(0));
}

#[test]
fn enabled_when() {
    let (ev, iso) = (link_control("ev"), link_control("iso"));
    let vals = |m: i64| HashMap::from([("aeMode".to_string(), m)]);
    assert!(ev.is_enabled(&vals(2)));
    assert!(!ev.is_enabled(&vals(1)));
    assert!(iso.is_enabled(&vals(1)));
    assert!(!iso.is_enabled(&HashMap::new()));
}

#[test]
fn validation_rejects_bit_without_rmw() {
    let mut p = link_profile();
    assert!(p.validate().is_ok());
    let i = p.controls.iter().position(|c| c.id == "hdr").unwrap();
    p.controls[i].rmw = None;
    assert!(p.validate().is_err());
}

#[test]
fn forbidden_selector_guard() {
    let t = link2c_topology();
    let xu9 = t.extension_units.iter().find(|u| u.guid == XU9).unwrap();
    assert!(link_profile().is_forbidden(&xu9.guid, 17));
    assert!(!link_profile().is_forbidden(&xu9.guid, 27));
    let all = all_forbidden_selectors();
    assert!(matches!(guard_write(&t, all, xu9.id, 17), Err(BackendError::Forbidden(_))));
    assert!(guard_write(&t, all, xu9.id, 27).is_ok());
    // Standard units are never extension units, so they pass.
    assert!(guard_write(&t, all, 5, 17).is_ok());
}

#[test]
fn forbidden_set_is_union_of_profiles_and_link_driver() {
    let all = all_forbidden_selectors();
    assert_eq!(all.len(), 1, "profile entry and code-driver entry are the same key");
    assert!(all.contains(&ForbiddenSelectorKey::new(&XU9.to_uppercase(), 17)));
    assert!(all.contains(&ForbiddenSelectorKey::new(transport::INSTA360_LINK_XU_GUID, 17)));
    let from_profiles = transport::forbidden_from_profiles(profile::bundled());
    assert!(from_profiles.contains(&ForbiddenSelectorKey::new(XU9, 17)));
}

#[test]
fn natural_defaults_decode() {
    let p = link_profile();
    let nd = p.natural_defaults.as_ref().unwrap();
    let std = nd.standard.as_ref().unwrap();
    assert_eq!((std["sharpness"], std["powerline"], std["focus-auto"]), (26, 2, 1));
    let prof = nd.profile.as_ref().unwrap();
    assert_eq!((prof["aeMode"], prof["ev"], prof["hdr"]), (2.0, 0.6, 1.0));
    assert_eq!(link_control("ev").wire_from_display_value(0.6), 60);
    assert!(DeviceProfile::generic().natural_defaults.is_none());
}

#[test]
fn natural_defaults_reject_unknown_ids() {
    let json = r#"{"name":"X","units":{},"controls":[],"forbiddenSelectors":[],"naturalDefaults":{"standard":{"nope":1}}}"#;
    assert!(DeviceProfile::from_json(json.as_bytes()).is_err());
}

#[test]
fn hex_int_forms() {
    let h = |s: &str| serde_json::from_str::<HexInt>(s);
    assert_eq!(h("\"0x2E1A\"").unwrap(), HexInt(0x2E1A));
    assert_eq!(h("\"0X2e1a\"").unwrap(), HexInt(0x2E1A));
    assert_eq!(h("\"2E1A\"").unwrap(), HexInt(0x2E1A), "prefix is optional, digits are always hex");
    assert_eq!(h("11802").unwrap(), HexInt(11802), "a bare number is decimal");
    assert!(h("\"zz\"").is_err());
    assert_eq!(serde_json::to_string(&HexInt(0x2E1A)).unwrap(), "\"0x2E1A\"");
    assert_eq!(serde_json::to_string(&HexInt(0x1)).unwrap(), "\"0x0001\"");
}

#[test]
fn matches_vendor_and_products() {
    let link = link_profile();
    assert!(link.matches(0x2E1A, 0x1234), "no productIDs: every product of the vendor");
    assert!(!link.matches(0x2E1B, 0x4C03));
    assert!(!DeviceProfile::generic().matches(0, 0));
}

#[test]
fn format_c_subset() {
    assert_eq!(format_c("%g", 0.6), "0.6");
    assert_eq!(format_c("%g", 250.0), "250");
    assert_eq!(format_c("%g", 100000.0), "100000");
    assert_eq!(format_c("%g", 1000000.0), "1e+06");
    assert_eq!(format_c("%g", 0.00001), "1e-05");
    assert_eq!(format_c("%g", 0.0001), "0.0001");
    assert_eq!(format_c("%g", -2.5), "-2.5");
    assert_eq!(format_c("%g", 0.0), "0");
    assert_eq!(format_c("%+.1f EV", 0.0), "+0.0 EV");
    assert_eq!(format_c("%+.1f EV", -2.0), "-2.0 EV");
    assert_eq!(format_c("%.0f%%", 12.5), "12%");
    assert_eq!(format_c("%5.1f|", 3.26), "  3.3|");
    assert_eq!(format_c("%-6.1f|", 2.5), "2.5   |");
    assert_eq!(format_c("%06.1f", -1.5), "-001.5");
    assert_eq!(format_c("%d", 42.9), "42");
    assert_eq!(format_c("%e", 12345.678), "1.234568e+04");
}

// MARK: Offset encodings (Anker)

#[test]
fn u8_at_offset() {
    let e = ProfileEncoding::U8AtOffset { offset: 1 };
    assert_eq!(e.size(), None, "length comes from GET_LEN");
    assert_eq!(e.decode(&[0x01, 0x23]), Some(0x23));
    assert_eq!(e.decode(&[0x01]), None, "buffer too short");
    assert_eq!(e.encode(50, None), None, "offset writes need the current buffer");
    assert_eq!(e.encode(50, Some(&[0x01])), None);
    assert_eq!(e.encode(50, Some(&[0x01, 0x23, 0xAA])), Some(vec![0x01, 50, 0xAA]));
    assert_eq!(e.encode(300, Some(&[0, 0])), Some(vec![0, 255]), "clamps to a byte");
}

#[test]
fn u16le_at_offset() {
    let e = ProfileEncoding::U16leAtOffset { offset: 2 };
    assert_eq!(e.size(), None);
    let mut buf = vec![0x00, 0x01, 0x5f, 0x00];
    buf.extend([0xEE; 56]);
    assert_eq!(e.decode(&buf), Some(95));
    assert_eq!(e.decode(&[0x00, 0x01, 0x5f]), None);
    assert_eq!(e.encode(65, None), None);
    assert_eq!(e.encode(65, Some(&[0x00, 0x01, 0x5f])), None);
    let out = e.encode(0x1234, Some(&buf)).unwrap();
    assert_eq!(out.len(), 60, "the whole device-sized buffer goes back");
    assert_eq!(out[2..=3], [0x34, 0x12]);
    assert_eq!(out[0..=1], [0x00, 0x01]);
    assert_eq!(out[4..], buf[4..]);
    assert_eq!(e.decode(&out), Some(0x1234));
}

#[test]
fn offset_encoding_json() {
    let de = |s: &str| serde_json::from_str::<ProfileEncoding>(s);
    let a = de(r#"{"type": "u8-at-offset", "offset": 3}"#).unwrap();
    assert_eq!(a, ProfileEncoding::U8AtOffset { offset: 3 });
    let b = de(r#"{"type": "u16le-at-offset", "offset": 2}"#).unwrap();
    assert_eq!(b, ProfileEncoding::U16leAtOffset { offset: 2 });
    for e in [a, b, ProfileEncoding::U8, ProfileEncoding::I16le, ProfileEncoding::BitInU16le { bit: 15 }] {
        assert_eq!(de(&serde_json::to_string(&e).unwrap()).unwrap(), e);
    }
    assert!(de(r#"{"type": "u8-at-offset", "offset": -1}"#).is_err());
    assert!(de(r#"{"type": "u8-at-offset", "offset": 65535}"#).is_err());
    assert!(de(r#"{"type": "u8-at-offset", "offset": 65534}"#).is_ok());
    assert!(de(r#"{"type": "u8-at-offset"}"#).is_err());
    assert!(de(r#"{"type": "bit-in-u16le", "bit": 16}"#).is_err());
    assert!(de(r#"{"type": "bit-in-u16le"}"#).is_err());
    assert!(de(r#"{"type": "nope"}"#).is_err());
    assert!(de(r#""u32""#).is_err());
}

#[test]
fn validation_rejects_offset_without_rmw() {
    for pid in [0x3367, 0x3369] {
        let mut p = anker(pid);
        assert!(p.validate().is_ok());
        p.controls[0].rmw = None;
        assert!(p.validate().is_err());
        p.controls[0].rmw = Some(false);
        assert!(p.validate().is_err());
    }
}

#[test]
fn bundled_anker_profiles_decode() {
    let (c310, c200) = (anker(0x3367), anker(0x3369));
    assert_eq!(c310.name, "AnkerWork C310");
    assert_eq!(ids(&c310), ["fov", "faceFocus", "faceExposure", "faceExposureAmount", "micNoiseReduction", "micPickup"]);
    assert_eq!(c200.name, "Anker PowerConf C200");
    assert_eq!(ids(&c200), ["fov", "hdr", "horizontalFlip"]);
    assert!(!c310.matches(0x291A, 0x3369));
    assert!(!c200.matches(0x291A, 0x3367));
    // Known-broken C310 selectors (HDR 0x13, flip 0x11) are not offered.
    assert!(!c310.controls.iter().any(|c| [0x11, 0x13].contains(&c.selector)));
}

#[test]
fn profile_guids_match_descriptor_bytes() {
    let (c310, c200) = (anker(0x3367), anker(0x3369));
    assert_eq!(one_xu_topology(4, &C310_GUID_BYTES).extension_units[0].guid, c310.guid_for("xu"));
    assert_eq!(one_xu_topology(6, &C200_GUID_BYTES).extension_units[0].guid, c200.guid_for("xu6"));
}

fn anker_device(pid: u16, name: &str, unit: u8, guid: &[u8; 16], fake: &FakeBackend) -> Device<FakeBackend> {
    Device::with_scheduler(info(0x291A, pid, name, one_xu_topology(unit, guid)), fake.clone(), instant())
}

#[test]
fn c200_fov_reads_and_writes_within_get_len_buffer() {
    let fake = FakeBackend::new();
    let mut buf = vec![0x00, 0x01, 78, 0x00];
    buf.extend((4..60).map(|i| i as u8));
    fake.set_cur(6, 0x10, &buf);
    let dev = anker_device(0x3369, "Anker PowerConf C200", 6, &C200_GUID_BYTES, &fake);
    let fov = dev.profile().control("fov").unwrap().clone();
    assert!(dev.supports(&fov));

    assert_eq!(dev.read_profile(&fov).unwrap(), 78);
    assert_eq!(fake.requests(), 2, "GET_LEN then GET_CUR");

    dev.write_profile(&fov, 95).unwrap();
    let w = fake.xu_writes().pop().unwrap();
    assert_eq!((w.unit, w.selector), (6, 0x10));
    assert_eq!(w.data.len(), 60, "SET_CUR uses the device-reported length");
    assert_eq!(w.data[2..=3], [95, 0]);
    for i in (0..60).filter(|i| !(2..=3).contains(i)) {
        assert_eq!(w.data[i], buf[i], "byte {i} changed");
    }
    assert_eq!(dev.read_profile(&fov).unwrap(), 95);
    assert_eq!(fake.requests(), 5, "GET_LEN is asked once: LEN, CUR, CUR, SET, CUR");
}

#[test]
fn c310_face_exposure_fields_share_one_selector() {
    let fake = FakeBackend::new();
    fake.set_cur(4, 0x0B, &[0x01, 35]); // enabled, amount 35 (0 EV)
    let dev = anker_device(0x3367, "AnkerWork C310", 4, &C310_GUID_BYTES, &fake);
    let on = dev.profile().control("faceExposure").unwrap().clone();
    let amount = dev.profile().control("faceExposureAmount").unwrap().clone();
    assert_eq!(dev.read_profile(&on).unwrap(), 1);
    assert_eq!(dev.read_profile(&amount).unwrap(), 35);
    dev.write_profile(&amount, 60).unwrap();
    assert_eq!(fake.xu_writes().last().unwrap().data, [0x01, 60], "amount write keeps the enable byte");
    dev.write_profile(&on, 0).unwrap();
    assert_eq!(fake.xu_writes().last().unwrap().data, [0x00, 60], "enable write keeps the amount byte");
}

/// A device that reports GET_LEN 60 but answers GET_CUR with 4 bytes.
struct ShortBackend {
    sets: Arc<Mutex<usize>>,
}

impl ControlBackend for ShortBackend {
    fn standard_get(&self, _: &crate::transport::Permit<'_>, _: &StandardControl, _: Query) -> crate::backend::Result<Vec<i64>> {
        Err(BackendError::Gone)
    }
    fn standard_set(&self, _: &crate::transport::Permit<'_>, _: &StandardControl, _: &[i64]) -> crate::backend::Result<()> {
        Err(BackendError::Gone)
    }
    fn xu_get(&self, _: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, q: Query, _: usize) -> crate::backend::Result<Vec<u8>> {
        Ok(if q == Query::Len { vec![60, 0] } else { vec![0x00, 0x01, 78, 0x00] })
    }
    fn xu_set(&self, _: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, _: &[u8]) -> crate::backend::Result<()> {
        *self.sets.lock().unwrap() += 1;
        Ok(())
    }
}

#[test]
fn short_read_is_not_written_back() {
    let sets = Arc::new(Mutex::new(0));
    let dev = Device::with_scheduler(
        info(0x291A, 0x3369, "C200", one_xu_topology(6, &C200_GUID_BYTES)),
        ShortBackend { sets: sets.clone() },
        instant(),
    );
    let fov = dev.profile().control("fov").unwrap().clone();
    assert!(matches!(dev.write_profile(&fov, 95), Err(BackendError::ShortRead { expected: 60, got: 4 })));
    assert_eq!(*sets.lock().unwrap(), 0);
}

/// Fixed-size encodings must not pick up a GET_LEN round trip.
#[test]
fn fixed_size_profile_read_skips_get_len() {
    let fake = FakeBackend::new();
    fake.set_cur(9, 30, &[2]); // XU9 sel 30, AE mode auto
    let dev = Device::with_scheduler(info(0x2E1A, 0x4C03, "Insta360 Link 2C", link2c_topology()), fake.clone(), instant());
    let ae = dev.profile().control("aeMode").unwrap().clone();
    assert_eq!(dev.read_profile(&ae).unwrap(), 2);
    assert_eq!(fake.requests(), 1);
}

#[test]
fn profile_control_without_its_unit_is_unsupported() {
    let fake = FakeBackend::new();
    let dev = Device::with_scheduler(info(0x2E1A, 0x4C03, "Link", Topology::default()), fake.clone(), instant());
    let ae = dev.profile().control("aeMode").unwrap().clone();
    assert!(!dev.supports(&ae));
    assert!(matches!(dev.read_profile(&ae), Err(BackendError::NoUnit(_))));
    assert!(matches!(dev.write_profile(&ae, 1), Err(BackendError::NoUnit(_))));
    assert_eq!(fake.requests(), 0);
}

// MARK: Standard controls through Device

#[test]
fn read_controls_collects_every_query() {
    let fake = FakeBackend::new();
    {
        let mut s = fake.state();
        s.std_cur.insert("zoom", vec![100]);
        s.std_min.insert("zoom", vec![100]);
        s.std_max.insert("zoom", vec![400]);
        s.std_info.insert("zoom", 0x01);
    }
    let dev = Device::with_scheduler(info(0x2E1A, 0x4C03, "Link 2C", link2c_topology()), fake.clone(), instant());
    let states = dev.read_controls();
    assert_eq!(states.len(), dev.available_controls().len());
    let z = states.iter().find(|s| s.id() == "zoom").unwrap();
    assert_eq!((z.cur.clone(), z.min.clone(), z.max.clone()), (Some(vec![100]), Some(vec![100]), Some(vec![400])));
    assert_eq!((z.res.clone(), z.def.clone()), (None, None));
    assert!(!z.can_set(), "info byte 0x01 has no SET bit");
    let other = states.iter().find(|s| s.id() == "focus").unwrap();
    assert_eq!(other.info, None);
    assert!(other.can_set());
}

#[test]
fn standard_write_pads_values_and_needs_the_unit() {
    let fake = FakeBackend::new();
    let dev = Device::with_scheduler(info(0x2E1A, 0x4C03, "Link 2C", link2c_topology()), fake.clone(), instant());
    dev.write(&std_control("pantilt"), &[5]).unwrap();
    assert_eq!(fake.calls(), [Call::StandardSet { id: "pantilt", values: vec![5, 0] }]);
    // This topology has no processing-unit extension of "exposure" in CT bits, but a device with no CT has no unit at all.
    let bare = Device::with_scheduler(info(1, 1, "bare", Topology::default()), fake.clone(), instant());
    assert!(matches!(bare.write(&std_control("zoom"), &[1]), Err(BackendError::NoUnit(_))));
    assert!(matches!(bare.read(&std_control("zoom"), Query::Cur), Err(BackendError::NoUnit(_))));
}

// MARK: Transport

#[test]
fn transport_refuses_forbidden_selector() {
    let fake = FakeBackend::new();
    let dev = link2c_device(&fake);
    let t = dev.transport();
    assert!(matches!(t.xu_set(9, 17, &[0]), Err(BackendError::Forbidden(_))));
    assert!(matches!(t.read_modify_write(9, 17, 1, |b| Ok(b.to_vec())), Err(BackendError::Forbidden(_))));
    assert!(fake.no_writes());
    assert_eq!(fake.requests(), 0, "a forbidden selector is not even read");
    assert!(t.xu_set(9, 2, &sel2()).is_ok());
    assert!(t.xu_get(9, 17, Query::Cur, 1).is_err(), "reads are allowed through; the fake just has no data");
    assert_eq!(fake.requests(), 2);
}

#[test]
fn transport_unknown_unit() {
    let fake = FakeBackend::new();
    let t = Transport::with_options(fake.clone(), link2c_topology(), all_forbidden_selectors().clone(), instant());
    assert!(matches!(t.xu_get(42, 1, Query::Cur, 1), Err(BackendError::NoUnit(_))));
    assert!(matches!(t.xu_set(42, 1, &[0]), Err(BackendError::NoUnit(_))));
    assert_eq!(fake.requests(), 0);
}

#[test]
fn xu_len_is_cached_and_rejects_short_answers() {
    let fake = FakeBackend::new();
    fake.set_cur(9, 3, &[0u8; 234]);
    let t = Transport::with_options(fake.clone(), link2c_topology(), all_forbidden_selectors().clone(), instant());
    assert_eq!(t.xu_len(9, 3).unwrap(), 234);
    assert_eq!(t.xu_len(9, 3).unwrap(), 234);
    assert_eq!(fake.requests(), 1);
    assert!(t.xu_len(9, 4).is_err(), "no data for sel 4");

    let short = Transport::with_options(ShortLen, link2c_topology(), all_forbidden_selectors().clone(), instant());
    assert!(matches!(short.xu_len(9, 1), Err(BackendError::ShortRead { expected: 2, got: 1 })));
}

struct ShortLen;
impl ControlBackend for ShortLen {
    fn standard_get(&self, _: &crate::transport::Permit<'_>, _: &StandardControl, _: Query) -> crate::backend::Result<Vec<i64>> {
        Err(BackendError::Gone)
    }
    fn standard_set(&self, _: &crate::transport::Permit<'_>, _: &StandardControl, _: &[i64]) -> crate::backend::Result<()> {
        Err(BackendError::Gone)
    }
    fn xu_get(&self, _: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, _: Query, _: usize) -> crate::backend::Result<Vec<u8>> {
        Ok(vec![7])
    }
    fn xu_set(&self, _: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, _: &[u8]) -> crate::backend::Result<()> {
        Ok(())
    }
}

#[test]
fn read_modify_write_round_trip() {
    let fake = FakeBackend::new();
    fake.set_cur(9, 2, &[1, 2, 3]);
    let t = Transport::with_options(fake.clone(), link2c_topology(), all_forbidden_selectors().clone(), instant());
    t.read_modify_write(9, 2, 3, |cur| Ok(cur.iter().map(|b| b + 1).collect())).unwrap();
    assert_eq!(fake.xu_writes()[0].data, [2, 3, 4]);
    // A modify error aborts before any write.
    let r = t.read_modify_write(9, 2, 3, |_| Err(BackendError::Gone));
    assert!(matches!(r, Err(BackendError::Gone)));
    assert_eq!(fake.xu_writes().len(), 1);
    // A wrong-length answer is rejected.
    assert!(matches!(t.read_modify_write(9, 2, 4, |c| Ok(c.to_vec())), Err(BackendError::ShortRead { expected: 4, got: 3 })));
}

#[test]
fn rate_limiter_spacing_and_cap() {
    let mut l = RateLimiter::new(0.005, 100);
    let times: Vec<f64> = (0..250).map(|_| l.reserve(0.0)).collect();
    for w in times.windows(2) {
        assert!(w[1] - w[0] >= 0.005 - 1e-9);
    }
    for i in 100..times.len() {
        assert!(times[i] - times[i - 100] >= 1.0 - 1e-9, "more than 100 in a second at {i}");
    }
    // An idle gap needs no wait.
    let mut m = RateLimiter::default();
    assert_eq!(m.reserve(10.0), 10.0);
    assert_eq!(m.reserve(11.0), 11.0);
}

#[test]
fn scheduler_sleeps_per_limiter() {
    let t = Arc::new(Mutex::new(0.0f64));
    let slept = Arc::new(Mutex::new(0.0f64));
    let (ct, st, ss) = (t.clone(), t.clone(), slept.clone());
    let s = Scheduler::with_clock(
        RateLimiter::new(0.005, 100),
        move || *ct.lock().unwrap(),
        move |d| {
            *ss.lock().unwrap() += d;
            *st.lock().unwrap() += d;
        },
    );
    for _ in 0..101 {
        s.perform(|| ());
    }
    assert!(*slept.lock().unwrap() >= 1.0 - 1e-9);
}

#[test]
fn scheduler_serializes_across_threads() {
    let s = Arc::new(Scheduler::instant());
    let inside = Arc::new(Mutex::new(0usize));
    let max_inside = Arc::new(Mutex::new(0usize));
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let (s, inside, max_inside) = (s.clone(), inside.clone(), max_inside.clone());
            std::thread::spawn(move || {
                for _ in 0..50 {
                    s.perform(|| {
                        let mut n = inside.lock().unwrap();
                        *n += 1;
                        let mut m = max_inside.lock().unwrap();
                        *m = (*m).max(*n);
                        drop(m);
                        *n -= 1;
                    });
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(*max_inside.lock().unwrap(), 1);
}

// MARK: User profiles

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("camdeck-core-{tag}-{}-{:?}", std::process::id(), std::thread::current().id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn user_json(name: &str, pid: &str) -> String {
    format!(
        r#"{{ "name": "{name}", "match": {{ "vendorID": "0x1234", "productIDs": ["{pid}"] }},
          "units": {{}}, "forbiddenSelectors": [], "controls": [] }}"#
    )
}

#[test]
fn load_dir_loads_valid_files_in_name_order_and_skips_bad_ones() {
    let dir = temp_dir("user");
    std::fs::write(dir.join("b.json"), user_json("B", "0x0002")).unwrap();
    std::fs::write(dir.join("a.JSON"), user_json("A", "0x0001")).unwrap();
    std::fs::write(dir.join("broken.json"), "{ not json").unwrap();
    std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
    let names: Vec<String> = profile::load_dir(&dir).into_iter().map(|p| p.name).collect();
    assert_eq!(names, ["A", "B"]);
    let (ok, rejected) = profile::load_dir_report(&dir);
    assert_eq!(ok.len(), 2);
    assert_eq!(rejected.len(), 1);
    assert!(rejected[0].0.ends_with("broken.json"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn missing_directory_yields_nothing() {
    let dir = temp_dir("missing");
    assert!(profile::load_dir(&dir.join("nope")).is_empty());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn user_profile_can_forbid_and_wins_lookup() {
    let json = r#"{ "name": "U", "match": { "vendorID": "0x2E1A" }, "units": {"x": "11111111-2222-3333-4444-555555555555"},
        "forbiddenSelectors": [{"unit": "x", "selector": 5}], "controls": [] }"#;
    let user = DeviceProfile::from_json(json.as_bytes()).unwrap();
    let mut all = vec![user];
    all.extend(profile::bundled().iter().cloned());
    assert_eq!(profile::find(&all, 0x2E1A, 0x4C03).unwrap().name, "U");
    assert!(transport::forbidden_from_profiles(&all).contains(&ForbiddenSelectorKey::new("11111111-2222-3333-4444-555555555555", 5)));
}

#[test]
fn validation_unknown_unit_and_raw_guid() {
    let ctl = |unit: &str| {
        format!(
            r#"{{"name":"X","units":{{}},"forbiddenSelectors":[],"controls":[{{"id":"a","title":"t","symbol":"s","section":"s",
            "unit":"{unit}","selector":1,"encoding":"u8","ui":{{"kind":"toggle"}}}}]}}"#
        )
    };
    assert!(DeviceProfile::from_json(ctl("nope").as_bytes()).is_err());
    assert!(DeviceProfile::from_json(ctl("6CB3ABAC-B431-5316-C4AC-D27A1F11A12E").as_bytes()).is_ok());
}

#[test]
fn format_c_ties_round_half_even_like_printf() {
    assert_eq!(format_c("%.1f", 0.25), "0.2");
    assert_eq!(format_c("%.1f", 0.35), "0.3"); // 0.35 is below the tie in binary
    assert_eq!(format_c("%.0f", 2.5), "2");
}

// MARK: Guard and pacing cannot be bypassed

/// Compile-level: `ControlBackend` methods take a `&Permit`, and `Permit` has no public constructor outside
/// `cfg(test)` / the `fake` feature (see the `compile_fail` doctest on `Permit`), and `Transport` no longer
/// hands out its backend. So the only route to a backend is `Transport`, which guards and schedules.
/// Runtime: a forbidden write through every public entry point reaches the backend zero times.
#[test]
fn forbidden_write_never_reaches_the_backend_through_any_public_path() {
    let fake = FakeBackend::new();
    let dev = link2c_device(&fake);
    let t = dev.transport();
    assert!(matches!(t.xu_set(9, 17, &[1]), Err(BackendError::Forbidden(_))));
    assert!(matches!(t.read_modify_write(9, 17, 1, |b| Ok(b.to_vec())), Err(BackendError::Forbidden(_))));
    assert!(matches!(t.with_rmw_lock(|| t.xu_set(9, 17, &[1])), Err(BackendError::Forbidden(_))));
    let mode_switch = ProfileControl { selector: 17, ..link_control("aeMode") };
    assert!(matches!(dev.write_profile(&mode_switch, 1), Err(BackendError::Forbidden(_))));
    assert_eq!(fake.requests(), 0);
}

#[test]
fn with_options_cannot_drop_bundled_forbidden_keys() {
    let fake = FakeBackend::new();
    let t = Transport::with_options(fake.clone(), link2c_topology(), Default::default(), instant());
    assert!(t.forbidden().is_superset(all_forbidden_selectors()));
    assert!(matches!(t.xu_set(9, 17, &[1]), Err(BackendError::Forbidden(_))));
    assert_eq!(fake.requests(), 0);
    // Extra keys are added on top.
    let extra: std::collections::HashSet<_> = [ForbiddenSelectorKey::new(XU9, 27)].into();
    let t = Transport::with_options(fake.clone(), link2c_topology(), extra, instant());
    assert!(matches!(t.xu_set(9, 27, &[1]), Err(BackendError::Forbidden(_))));
    assert!(matches!(t.xu_set(9, 17, &[1]), Err(BackendError::Forbidden(_))));
    assert_eq!(fake.requests(), 0);
}

#[test]
fn with_transport_rejects_a_transport_for_another_topology() {
    let i = info(0x2E1A, 0x4C03, "Link 2C", link2c_topology());
    let other = Transport::with_options(FakeBackend::new(), Topology::default(), Default::default(), instant());
    assert!(matches!(Device::with_transport(i.clone(), link_profile(), other), Err(BackendError::InvalidArgument(_))));
    let same = Transport::with_options(FakeBackend::new(), link2c_topology(), Default::default(), instant());
    assert!(Device::with_transport(i, link_profile(), same).is_ok());
}

#[test]
fn with_profiles_prefers_user_profiles_and_adds_their_forbidden_selectors() {
    let mut user = link_profile();
    user.name = "My Link".into();
    user.forbidden_selectors.push(profile::ForbiddenSelector { unit: XU9.into(), selector: 27, reason: None });
    let fake = FakeBackend::new();
    let dev = Device::with_profiles(info(0x2E1A, 0x4C03, "Link 2C", link2c_topology()), fake.clone(), &[user]);
    assert_eq!(dev.profile().name, "My Link");
    assert!(dev.transport().forbidden().contains(&ForbiddenSelectorKey::new(XU9, 27)));
    assert!(dev.transport().forbidden().is_superset(all_forbidden_selectors()));
    // No matching user profile: the bundled one.
    let dev = Device::with_profiles(info(0x2E1A, 0x4C03, "Link 2C", link2c_topology()), fake, &[]);
    assert_eq!(dev.profile().name, link_profile().name);
}

#[test]
fn bundled_profiles_all_load() {
    assert_eq!(profile::bundled().len(), 3, "a bundled profile was dropped");
}

#[test]
fn rmw_lock_is_reentrant() {
    let fake = FakeBackend::new();
    fake.set_cur(9, 2, &[1, 2, 3]);
    let t = Transport::with_options(fake.clone(), link2c_topology(), Default::default(), instant());
    let r = t.with_rmw_lock(|| t.with_rmw_lock(|| t.read_modify_write(9, 2, 3, |c| Ok(c.iter().map(|b| b * 2).collect()))));
    r.unwrap();
    assert_eq!(fake.xu_writes()[0].data, [2, 4, 6]);
}

/// A backend that sends `wire` OS requests per call, pacing before each after the first, as the contract says.
struct MultiRequest {
    wire: usize,
}

impl ControlBackend for MultiRequest {
    fn standard_get(&self, p: &crate::transport::Permit<'_>, _: &StandardControl, _: Query) -> crate::backend::Result<Vec<i64>> {
        (1..self.wire).for_each(|_| p.pace());
        Ok(vec![0, 0])
    }
    fn standard_set(&self, p: &crate::transport::Permit<'_>, _: &StandardControl, _: &[i64]) -> crate::backend::Result<()> {
        (1..self.wire).for_each(|_| p.pace());
        Ok(())
    }
    fn xu_get(&self, p: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, _: Query, n: usize) -> crate::backend::Result<Vec<u8>> {
        (1..self.wire).for_each(|_| p.pace());
        Ok(vec![0; n])
    }
    fn xu_set(&self, p: &crate::transport::Permit<'_>, _: &ExtensionUnit, _: u8, _: &[u8]) -> crate::backend::Result<()> {
        (1..self.wire).for_each(|_| p.pace());
        Ok(())
    }
}

/// A scheduler on a simulated clock that advances only when it sleeps; returns it and the reservation times.
fn simulated_scheduler() -> (Arc<Scheduler>, Arc<Mutex<Vec<f64>>>) {
    let now = Arc::new(Mutex::new(0.0f64));
    let times = Arc::new(Mutex::new(Vec::new()));
    let (n1, n2, t1) = (now.clone(), now.clone(), times.clone());
    let s = Scheduler::with_clock(
        RateLimiter::default(),
        move || {
            let t = *n1.lock().unwrap();
            t1.lock().unwrap().push(t);
            t
        },
        move |d| *n2.lock().unwrap() += d,
    );
    (Arc::new(s), times)
}

#[test]
fn pacing_counts_wire_requests_not_calls() {
    let (sched, clock_reads) = simulated_scheduler();
    let dev = Device::with_scheduler(info(0x2E1A, 0x4C03, "Link 2C", link2c_topology()), MultiRequest { wire: 3 }, sched.clone());
    let pantilt = std_control("pantilt");
    for _ in 0..100 {
        dev.read(&pantilt, Query::Cur).unwrap();
    }
    // One limiter reservation (one clock read) per wire request: 100 calls x 3 requests.
    assert_eq!(clock_reads.lock().unwrap().len(), 300);
    // 300 requests under a 100/s cap take about two simulated seconds; unpaced, 100 calls would take one.
    let elapsed = *clock_reads.lock().unwrap().last().unwrap();
    assert!(elapsed >= 1.9, "the scheduler slept for the paced requests too: {elapsed}");
}

// MARK: Multi-function descriptors

/// Two VideoControl interfaces (0 and 2), each with a camera terminal and one extension unit.
fn two_function_descriptor() -> Vec<u8> {
    let mut d = Vec::new();
    for (iface, ct_id, ct_bits, xu_id, guid) in [(0u8, 1u8, 0x0Au8, 3u8, C310_GUID_BYTES), (2, 5, 0x02, 6, C200_GUID_BYTES)] {
        d.extend([0x09, 0x04, iface, 0x00, 0x00, 0x0E, 0x01, 0x00, 0x00]);
        d.extend([18, 0x24, 0x02, ct_id, 0x01, 0x02, 0, 0, 0, 0, 0, 0, 0, 0, 3, ct_bits, 0, 0]);
        d.extend([28, 0x24, 0x06, xu_id]);
        d.extend(guid);
        d.extend([15, 1, 4, 3, 0x00, 0xf8, 0x27, 0]);
        // A VideoStreaming interface in between, whose class-specific descriptors are ignored.
        d.extend([0x09, 0x04, iface + 1, 0x00, 0x00, 0x0E, 0x02, 0x00, 0x00]);
    }
    d
}

#[test]
fn parse_interface_keeps_one_function() {
    let d = two_function_descriptor();
    // `parse` keeps Swift semantics: CT from the first VC interface, XUs from all.
    let all = topology::parse(&d);
    assert_eq!((all.control_interface, all.camera_terminal.map(|u| u.id)), (0, Some(1)));
    assert_eq!(all.extension_units.iter().map(|u| u.id).collect::<Vec<_>>(), [3, 6]);
    assert_eq!(topology::parse_interface(&d, None), all);

    let second = topology::parse_interface(&d, Some(2));
    assert!(second.has_video_control);
    assert_eq!(second.control_interface, 2);
    assert_eq!(second.camera_terminal.map(|u| (u.id, u.bm_controls)), Some((5, 0x02)));
    assert_eq!(second.extension_units.iter().map(|u| u.id).collect::<Vec<_>>(), [6]);

    let first = topology::parse_interface(&d, Some(0));
    assert_eq!(first.extension_units.iter().map(|u| u.id).collect::<Vec<_>>(), [3]);
    assert!(!topology::parse_interface(&d, Some(1)).has_video_control, "1 is a streaming interface");
    assert!(!topology::parse_interface(&d, Some(7)).has_video_control);
}
