//! Parsing of Windows device interface paths and device instance IDs. Pure; tested on every host.
//!
//! A UVC camera's interface path looks like
//! `\\?\usb#vid_2e1a&pid_4c01&mi_00#7&1a2b3c4d&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global`
//! and its device instance ID like `USB\VID_2E1A&PID_4C01&MI_00\7&1A2B3C4D&0&0000`. The composite
//! parent (the USB device itself) is `USB\VID_2E1A&PID_4C01\<serial or generated id>`.
//! Format: <https://learn.microsoft.com/en-us/windows-hardware/drivers/install/standard-usb-identifiers>.

/// IDs found in a `usb#vid_…&pid_…[&mi_…]` path or a `USB\VID_…&PID_…[&MI_…]` instance ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsbIds {
    pub vendor_id: u16,
    pub product_id: u16,
    /// `MI_xx`: the first interface number of the function, present on children of a composite device.
    pub interface: Option<u8>,
}

/// The hex digits following `key` (case-insensitive), exactly `digits` of them.
fn hex_after(s: &str, key: &str, digits: usize) -> Option<u32> {
    let lower = s.to_ascii_lowercase();
    let at = lower.find(key)? + key.len();
    let hex = lower.get(at..at + digits)?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(hex, 16).ok()
}

/// VID / PID / interface number from an interface path or instance ID; `None` for non-USB cameras.
pub fn parse_usb_ids(s: &str) -> Option<UsbIds> {
    Some(UsbIds {
        vendor_id: hex_after(s, "vid_", 4)? as u16,
        product_id: hex_after(s, "pid_", 4)? as u16,
        interface: hex_after(s, "&mi_", 2).map(|v| v as u8),
    })
}

/// Whether an instance ID names the USB device node itself (enumerated by the hub), not a function of
/// a composite device (`&MI_xx`) or a node of another enumerator.
pub fn is_usb_device_instance(id: &str) -> bool {
    id.get(..4).is_some_and(|p| p.eq_ignore_ascii_case("USB\\")) && parse_usb_ids(id).is_some_and(|ids| ids.interface.is_none())
}

/// The USB serial number from a USB *device* instance ID (`USB\VID_xxxx&PID_xxxx\<instance>`).
///
/// When the device has an `iSerialNumber`, the hub driver uses it as the instance part. Otherwise
/// Windows generates one from the parent's location, which always contains `&` (e.g. `5&2f5e2a1c&0&3`),
/// so an instance part with `&` means "no serial". Heuristic, not a documented contract.
pub fn serial_from_instance_id(id: &str) -> Option<String> {
    if !is_usb_device_instance(id) {
        return None;
    }
    let serial = id.rsplit('\\').next()?;
    (!serial.is_empty() && !serial.contains('&') && id.matches('\\').count() == 2).then(|| serial.to_string())
}

/// Hub port from `DEVPKEY_Device_LocationInfo` (`Port_#0002.Hub_#0003`), the fallback when
/// `DEVPKEY_Device_Address` is unavailable.
pub fn port_from_location(location: &str) -> Option<u32> {
    let lower = location.to_ascii_lowercase();
    let at = lower.find("port_#")? + "port_#".len();
    let digits: String = lower[at..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|p| *p > 0)
}

/// Splits a `REG_MULTI_SZ`-style UTF-16 list (as `CM_Get_Device_Interface_ListW` returns) into strings.
pub fn parse_multi_sz(buf: &[u16]) -> Vec<String> {
    buf.split(|c| *c == 0).filter(|s| !s.is_empty()).map(String::from_utf16_lossy).collect()
}

/// A UTF-16 buffer up to its first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    String::from_utf16_lossy(buf.split(|c| *c == 0).next().unwrap_or(&[]))
}

/// NUL-terminated UTF-16 for a Win32 `PCWSTR`.
pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = r"\\?\usb#vid_2e1a&pid_4c01&mi_00#7&1a2b3c4d&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global";

    #[test]
    fn ids_from_symbolic_link() {
        assert_eq!(parse_usb_ids(LINK), Some(UsbIds { vendor_id: 0x2E1A, product_id: 0x4C01, interface: Some(0) }));
    }

    #[test]
    fn ids_from_instance_ids_any_case() {
        assert_eq!(
            parse_usb_ids(r"USB\VID_046D&PID_085E&MI_02\6&2A3B4C5D&0&0002"),
            Some(UsbIds { vendor_id: 0x046D, product_id: 0x085E, interface: Some(2) })
        );
        assert_eq!(
            parse_usb_ids(r"USB\VID_046D&PID_085E\ABCDEF12"),
            Some(UsbIds { vendor_id: 0x046D, product_id: 0x085E, interface: None })
        );
    }

    #[test]
    fn non_usb_and_malformed_paths_have_no_ids() {
        for s in [
            r"\\?\display#int3470#4&1835d135&0&uid13424#{e5323777-f976-4f5b-9b55-b94699c46e44}\{bf89b5a5-61f7-4127-a279-e187013d7caf}",
            r"\\?\usb#vid_2e1a#x",
            r"\\?\usb#vid_2e1&pid_4c01#x",
            r"\\?\usb#vid_zzzz&pid_4c01#x",
            "",
        ] {
            assert_eq!(parse_usb_ids(s), None, "{s}");
        }
    }

    #[test]
    fn usb_device_instance_detection() {
        assert!(is_usb_device_instance(r"USB\VID_2E1A&PID_4C01\IAHEA2104B0C47"));
        assert!(is_usb_device_instance(r"usb\vid_2e1a&pid_4c01\5&2f5e2a1c&0&3"));
        assert!(!is_usb_device_instance(r"USB\VID_2E1A&PID_4C01&MI_00\7&1A2B3C4D&0&0000"));
        assert!(!is_usb_device_instance(r"USB\ROOT_HUB30\4&2E7A1F3C&0&0"));
        assert!(!is_usb_device_instance(r"SWD\VID_2E1A&PID_4C01\X"));
    }

    #[test]
    fn serial_only_when_the_device_reports_one() {
        assert_eq!(serial_from_instance_id(r"USB\VID_2E1A&PID_4C01\IAHEA2104B0C47").as_deref(), Some("IAHEA2104B0C47"));
        assert_eq!(serial_from_instance_id(r"USB\VID_2E1A&PID_4C01\5&2F5E2A1C&0&3"), None);
        assert_eq!(serial_from_instance_id(r"USB\VID_2E1A&PID_4C01&MI_00\7&1A2B3C4D&0&0000"), None);
        assert_eq!(serial_from_instance_id(r"USB\VID_2E1A&PID_4C01\"), None);
    }

    #[test]
    fn hub_port_from_location_info() {
        assert_eq!(port_from_location("Port_#0002.Hub_#0003"), Some(2));
        assert_eq!(port_from_location("port_#0014.hub_#0001"), Some(14));
        assert_eq!(port_from_location("Port_#0000.Hub_#0001"), None);
        assert_eq!(port_from_location("0000.0014.0000.002.000.000.000.000.000"), None);
    }

    #[test]
    fn wide_string_helpers() {
        let mut list = to_wide(LINK);
        list.extend(to_wide("second"));
        list.push(0);
        assert_eq!(parse_multi_sz(&list), vec![LINK.to_string(), "second".to_string()]);
        assert_eq!(parse_multi_sz(&[0]), Vec::<String>::new());
        assert_eq!(from_wide(&list), LINK);
        assert_eq!(from_wide(&[]), "");
    }
}
