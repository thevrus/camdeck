//! sysfs lookups for UVC cameras, rooted at a configurable directory (`/sys` in production, a fake tree in tests).
//! Plain `std::fs`, no ioctls, so it is tested on any Unix host.
//!
//! Layout relied on (uvcvideo registers its v4l2_device on the VideoControl `usb_interface`, uvc_driver.c
//! `v4l2_device_register(&intf->dev, ...)`, so a video node's `device` is that interface):
//! ```text
//! /sys/class/video4linux/videoN/device  -> .../usbB/B-P/B-P:C.I   (the VideoControl interface)
//! .../usbB/B-P/{idVendor,idProduct,product,serial,descriptors,bConfigurationValue,version,speed}
//! ```

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use camdeck_core::backend::UsbLink;

/// `videoN` entries under `<root>/class/video4linux`, sorted by N.
pub fn video_nodes(root: &Path) -> io::Result<Vec<(u32, String)>> {
    let mut out = Vec::new();
    for entry in fs::read_dir(root.join("class/video4linux"))? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if let Some(n) = name.strip_prefix("video").and_then(|d| d.parse::<u32>().ok()) {
            out.push((n, name));
        }
    }
    out.sort();
    Ok(out)
}

/// The kernel driver bound to the node's parent interface (`device/driver` link target's name), e.g. "uvcvideo".
pub fn driver_name(root: &Path, node: &str) -> Option<String> {
    let target = fs::canonicalize(root.join("class/video4linux").join(node).join("device/driver")).ok()?;
    Some(target.file_name()?.to_string_lossy().into_owned())
}

/// The USB device directory above a video node: the first ancestor of the resolved `device` link that has an
/// `idVendor` attribute (the link itself points at the interface, which does not).
pub fn usb_device_dir(root: &Path, node: &str) -> Option<PathBuf> {
    let iface = fs::canonicalize(root.join("class/video4linux").join(node).join("device")).ok()?;
    iface.ancestors().take(4).find(|d| d.join("idVendor").is_file()).map(Path::to_path_buf)
}

/// `bInterfaceNumber` of the VideoControl interface a video node hangs off (its `device` link), so the
/// functions of a multi-function camera are told apart.
pub fn interface_number(root: &Path, node: &str) -> Option<u8> {
    let iface = root.join("class/video4linux").join(node).join("device");
    u8::from_str_radix(&read_attr(&iface, "bInterfaceNumber")?, 16).ok()
}

/// A text attribute, trimmed; `None` if missing or empty.
pub fn read_attr(dir: &Path, name: &str) -> Option<String> {
    let s = fs::read_to_string(dir.join(name)).ok()?;
    let s = s.trim();
    (!s.is_empty()).then(|| s.to_owned())
}

/// A hex attribute such as `idVendor` ("046d").
pub fn read_hex_u16(dir: &Path, name: &str) -> Option<u16> {
    u16::from_str_radix(&read_attr(dir, name)?, 16).ok()
}

/// What enumeration needs from a USB device directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbAttrs {
    pub vendor_id: u16,
    pub product_id: u16,
    pub product: Option<String>,
    pub serial: Option<String>,
    /// The active configuration's raw descriptor block (config descriptor + all its sub-descriptors).
    pub config_descriptor: Vec<u8>,
}

pub fn read_usb_attrs(dir: &Path) -> Option<UsbAttrs> {
    let raw = fs::read(dir.join("descriptors")).ok()?;
    let active = read_attr(dir, "bConfigurationValue").and_then(|s| s.parse::<u8>().ok());
    Some(UsbAttrs {
        vendor_id: read_hex_u16(dir, "idVendor")?,
        product_id: read_hex_u16(dir, "idProduct")?,
        product: read_attr(dir, "product"),
        serial: read_attr(dir, "serial"),
        config_descriptor: config_descriptor(&raw, active).map(<[u8]>::to_vec).unwrap_or_default(),
    })
}

/// Picks one configuration out of the sysfs `descriptors` blob.
///
/// Documentation/ABI/stable/sysfs-bus-usb: the file is the device descriptor followed by the descriptors of
/// each configuration, bus-endian; `wTotalLength` "can not be trusted", but every `bLength` can, so this walks
/// descriptor by descriptor and starts a new configuration at each CONFIGURATION (type 2) descriptor.
/// Returns the configuration whose `bConfigurationValue` is `active`, else the first one. A truncated trailing
/// descriptor ends the walk (everything before it is kept).
pub fn config_descriptor(raw: &[u8], active: Option<u8>) -> Option<&[u8]> {
    const DEVICE: u8 = 0x01;
    const CONFIGURATION: u8 = 0x02;
    if raw.len() < 2 || raw[1] != DEVICE || raw[0] < 2 {
        return None;
    }
    let mut starts = Vec::new();
    let mut i = raw[0] as usize;
    while i + 2 <= raw.len() {
        let len = raw[i] as usize;
        if len < 2 || i + len > raw.len() {
            break;
        }
        if raw[i + 1] == CONFIGURATION {
            starts.push(i);
        }
        i += len;
    }
    let end = i;
    let configs: Vec<&[u8]> =
        starts.iter().enumerate().map(|(k, &s)| &raw[s..starts.get(k + 1).copied().unwrap_or(end)]).collect();
    let value = |c: &&[u8]| (c[0] >= 9 && c.len() >= 9).then(|| c[5]);
    active.and_then(|a| configs.iter().find(|c| value(c) == Some(a))).or_else(|| configs.first()).copied()
}

/// sysfs `version` ("%2x.%02x" of bcdUSB, e.g. " 3.20") -> 0x0320.
pub fn parse_bcd_version(s: &str) -> Option<u16> {
    let (major, minor) = s.trim().split_once('.')?;
    let major = u16::from_str_radix(major.trim(), 16).ok()?;
    let minor = u16::from_str_radix(minor.trim(), 16).ok()?;
    (major <= 0xFF && minor <= 0xFF).then_some(major << 8 | minor)
}

/// sysfs `speed` ("1.5", "12", "480", "5000", "10000", "20000") -> Mbit/s rounded down; `None` for "unknown".
pub fn parse_speed_mbps(s: &str) -> Option<u32> {
    let s = s.trim();
    s.split('.').next()?.parse().ok()
}

/// bcdUSB and negotiated speed for the camera behind a video node.
pub fn usb_link(root: &Path, node: &str) -> Option<UsbLink> {
    let dir = usb_device_dir(root, node)?;
    Some(UsbLink {
        bcd_usb: parse_bcd_version(&read_attr(&dir, "version")?)?,
        speed_mbps: parse_speed_mbps(&read_attr(&dir, "speed")?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A throwaway directory, removed on drop.
    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let p = std::env::temp_dir().join(format!(
                "camdeck-sysfs-{}-{}",
                std::process::id(),
                N.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            TempDir(fs::canonicalize(p).unwrap())
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const DEV_DESC: [u8; 18] = [18, 1, 0x20, 0x03, 0xEF, 2, 1, 9, 0x6d, 0x04, 0x5a, 0x08, 0, 1, 1, 2, 3, 1];

    fn config(value: u8, body: &[u8]) -> Vec<u8> {
        let total = (9 + body.len()) as u16;
        let mut c = vec![9, 2, total as u8, (total >> 8) as u8, 1, value, 0, 0x80, 250];
        c.extend_from_slice(body);
        c
    }

    const VC_IFACE: [u8; 9] = [9, 4, 0, 0, 1, 0x0E, 0x01, 0, 0];

    /// Mirrors a real tree: class/video4linux/videoN is a link into devices/, whose `device` link points at the
    /// VideoControl interface under the USB device.
    fn fake_sysfs(root: &Path) -> PathBuf {
        let usbdev = root.join("devices/pci0000:00/0000:00:14.0/usb1/1-2");
        let iface = usbdev.join("1-2:1.0");
        fs::create_dir_all(root.join("bus/usb/drivers/uvcvideo")).unwrap();
        fs::create_dir_all(root.join("class/video4linux")).unwrap();
        for (k, v) in [
            ("idVendor", "046d\n"),
            ("idProduct", "085a\n"),
            ("product", "Logitech BRIO\n"),
            ("serial", "ABC123\n"),
            ("bConfigurationValue", "1\n"),
            ("version", " 3.20\n"),
            ("speed", "480\n"),
        ] {
            fs::create_dir_all(&usbdev).unwrap();
            fs::write(usbdev.join(k), v).unwrap();
        }
        let mut raw = DEV_DESC.to_vec();
        raw.extend(config(1, &VC_IFACE));
        fs::write(usbdev.join("descriptors"), raw).unwrap();
        for n in ["video0", "video1"] {
            let node = iface.join("video4linux").join(n);
            fs::create_dir_all(&node).unwrap();
            symlink("../../../1-2:1.0", node.join("device")).unwrap();
            symlink(&node, root.join("class/video4linux").join(n)).unwrap();
        }
        symlink("../../../../../../bus/usb/drivers/uvcvideo", iface.join("driver")).unwrap();
        fs::write(iface.join("bInterfaceNumber"), "0a\n").unwrap();
        // A non-video entry the scan must ignore.
        fs::create_dir_all(root.join("class/video4linux/v4l-subdev0")).unwrap();
        usbdev
    }

    #[test]
    fn resolves_nodes_driver_and_usb_device() {
        let t = TempDir::new();
        let usbdev = fake_sysfs(&t.0);
        assert_eq!(video_nodes(&t.0).unwrap(), vec![(0, "video0".into()), (1, "video1".into())]);
        assert_eq!(driver_name(&t.0, "video0").as_deref(), Some("uvcvideo"));
        assert_eq!(usb_device_dir(&t.0, "video0"), Some(usbdev.clone()));
        assert_eq!(usb_device_dir(&t.0, "video1"), Some(usbdev.clone()));
        assert_eq!(usb_device_dir(&t.0, "video9"), None);
        assert_eq!(interface_number(&t.0, "video0"), Some(0x0a), "hex, like every sysfs USB attribute");
        assert_eq!(interface_number(&t.0, "video9"), None);

        let a = read_usb_attrs(&usbdev).unwrap();
        assert_eq!((a.vendor_id, a.product_id), (0x046d, 0x085a));
        assert_eq!(a.product.as_deref(), Some("Logitech BRIO"));
        assert_eq!(a.serial.as_deref(), Some("ABC123"));
        assert_eq!(a.config_descriptor, config(1, &VC_IFACE));

        assert_eq!(usb_link(&t.0, "video0"), Some(UsbLink { bcd_usb: 0x0320, speed_mbps: 480 }));
        assert!(usb_link(&t.0, "video0").unwrap().is_degraded());
    }

    #[test]
    fn missing_serial_is_none() {
        let t = TempDir::new();
        let usbdev = fake_sysfs(&t.0);
        fs::remove_file(usbdev.join("serial")).unwrap();
        assert_eq!(read_usb_attrs(&usbdev).unwrap().serial, None);
    }

    #[test]
    fn strips_device_descriptor_and_picks_active_config() {
        let c1 = config(1, &VC_IFACE);
        let c2 = config(2, &[9, 4, 0, 0, 0, 0xFF, 0, 0, 0]);
        let mut raw = DEV_DESC.to_vec();
        raw.extend(&c1);
        raw.extend(&c2);
        assert_eq!(config_descriptor(&raw, Some(1)), Some(&c1[..]));
        assert_eq!(config_descriptor(&raw, Some(2)), Some(&c2[..]));
        assert_eq!(config_descriptor(&raw, None), Some(&c1[..]));
        assert_eq!(config_descriptor(&raw, Some(7)), Some(&c1[..]));
    }

    #[test]
    fn ignores_untrusted_total_length_and_truncation() {
        // wTotalLength claims 0x400 bytes; the walk trusts bLength only. A truncated trailing descriptor is dropped.
        let mut c = config(1, &VC_IFACE);
        c[2] = 0x00;
        c[3] = 0x04;
        let mut raw = DEV_DESC.to_vec();
        raw.extend(&c);
        raw.extend([9, 4, 1]);
        assert_eq!(config_descriptor(&raw, Some(1)), Some(&c[..]));
    }

    #[test]
    fn rejects_non_device_blobs() {
        assert_eq!(config_descriptor(&[], None), None);
        assert_eq!(config_descriptor(&[9, 2, 9, 0, 1, 1, 0, 0x80, 50], None), None);
        assert_eq!(config_descriptor(&DEV_DESC, None), None);
    }

    #[test]
    fn parses_version_and_speed() {
        assert_eq!(parse_bcd_version(" 3.20"), Some(0x0320));
        assert_eq!(parse_bcd_version(" 2.00\n"), Some(0x0200));
        assert_eq!(parse_bcd_version("3.10"), Some(0x0310));
        assert_eq!(parse_bcd_version("bogus"), None);
        assert_eq!(parse_speed_mbps("1.5"), Some(1));
        assert_eq!(parse_speed_mbps("12"), Some(12));
        assert_eq!(parse_speed_mbps("5000\n"), Some(5000));
        assert_eq!(parse_speed_mbps("20000"), Some(20000));
        assert_eq!(parse_speed_mbps("unknown"), None);
    }
}
